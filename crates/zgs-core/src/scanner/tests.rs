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
        cockpit_agy_root: root.join("cockpit-agy"),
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

fn dynamic_sessions_dir(codex_home: &Path, now: DateTime<Utc>) -> PathBuf {
    codex_home
        .join("sessions")
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string())
}

#[test]
fn codex_rotating_sweep_discovers_frozen_file_beyond_88_and_evicts_idle_extra() {
    let tmp = std::env::temp_dir().join(format!("zgs-scanner-sweep-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let now = Utc::now();
    let sessions_dir = dynamic_sessions_dir(&paths.codex_home, now);
    fs::create_dir_all(&sessions_dir).unwrap();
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
    for (i, fp) in file_paths.iter().enumerate().take(40).skip(24) {
        let mut idle = CodexFileState::new(format!("sid{i:03}"), paths.codex_home.clone(), "Codex".into());
        idle.phase = "completed".into();
        idle.ended_at = Some(now - Duration::seconds(60));
        idle.last_activity = now - Duration::seconds(60);
        scanner.codex.insert(fp.clone(), idle);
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
        let now = Utc::now();
        let sessions_dir = dynamic_sessions_dir(&paths.codex_home, now);
        fs::create_dir_all(&sessions_dir).unwrap();
        let rollout = sessions_dir.join("rollout-2026-12-26T09-00-00-sid_nb.jsonl");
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
        let cdir = dynamic_sessions_dir(&paths.codex_home, now);
        fs::create_dir_all(&cdir).unwrap();
        let cfile = cdir.join("rollout-2026-12-26T00-00-00-c_hist.jsonl");
        let ref_start_s = ref_start.to_rfc3339();
        let ref_end_s = ref_end.to_rfc3339();
        let gen_start_s = gen_start.to_rfc3339();
        fs::write(
            &cfile,
            format!(
                concat!(
                    r#"{{"timestamp":"{0}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t1"}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{1}","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3-astra","usage":{{"output_tokens":500}}}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{1}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"t1"}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{2}","type":"event_msg","payload":{{"type":"task_started","turn_id":"t2"}}}}"#,
                    "\n",
                ),
                ref_start_s, ref_end_s, gen_start_s,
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
                concat!(
                    r#"{{"step_index":1,"type":"USER_INPUT","status":"DONE","created_at":"{0}","content":"q1"}}"#,
                    "\n",
                    r#"{{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{0}","model":"gemini-4-neon","output_tokens":500,"tool_calls":[]}}"#,
                    "\n",
                    r#"{{"step_index":3,"type":"USER_INPUT","status":"DONE","created_at":"{1}","content":"q2"}}"#,
                    "\n",
                ),
                ref_start_s, gen_start_s,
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
                concat!(
                    r#"{{"timestamp":"{0}","type":"user","message":{{"content":"q1"}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{1}","type":"assistant","message":{{"id":"m1","model":"claude-opus","stop_reason":"end_turn","usage":{{"output_tokens":500}}}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{2}","type":"user","message":{{"content":"q2"}}}}"#,
                    "\n",
                ),
                ref_start_s, ref_end_s, gen_start_s,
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
                r#"{{"turns":[{{"turnNumber":2,"primaryModelId":"grok-4","outputTokens":0,"startedAt":"{gen_start_s}"}}]}}"#,
            ),
        )
        .unwrap();
        fs::write(
            gdir.join("updates.jsonl"),
            format!(
                concat!(
                    r#"{{"timestamp":"{0}","params":{{"update":{{"sessionUpdate":"turn_completed","turnNumber":1,"modelId":"grok-4","usage":{{"outputTokens":500,"apiDurationMs":10000}}}}}}}}"#,
                    "\n",
                    r#"{{"timestamp":"{1}","params":{{"update":{{"sessionUpdate":"agent_message_chunk","text":"thinking"}}}}}}"#,
                    "\n",
                ),
                ref_end_s, gen_start_s,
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
    let now = Utc::now();
    let sessions_dir = dynamic_sessions_dir(&paths.codex_home, now);
    fs::create_dir_all(&sessions_dir).unwrap();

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
    let now = Utc::now();
    let sessions_dir = dynamic_sessions_dir(&paths.codex_home, now);
    fs::create_dir_all(&sessions_dir).unwrap();
    let rollout = sessions_dir.join("rollout-2026-12-26T09-00-00-sid_mg.jsonl");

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
    let now = Utc::now();
    let sessions_dir = dynamic_sessions_dir(&paths.codex_home, now);
    fs::create_dir_all(&sessions_dir).unwrap();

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
    let rate = compute_rate_with_history(inputs.samples, &[], &inputs.folded, now);
    assert_eq!(rate.measured_tok_s, (count * 2 - 8) as f64);
    assert_eq!(rate.sparkline_60s[58], (count * 2) as f64);
    assert!(state.overflow.evaluate(now + Duration::seconds(61)).is_none());
}

#[test]
fn grok_nested_project_session_dirs_and_claude_subagents_are_scanned() {
    let now = Utc::now();
    let tmp = std::env::temp_dir().join(format!("zgs-depth-scan-{}", uuid::Uuid::new_v4()));
    let paths = isolated_paths(&tmp);

    // Grok real directory layout: ~/.grok/sessions/<project-slug>/<session-uuid>/updates.jsonl
    let grok_sess = paths.grok_dir.join("sessions").join("proj-a").join("sess-uuid-1");
    fs::create_dir_all(&grok_sess).unwrap();
    write_events(
        &grok_sess.join("updates.jsonl"),
        &[
            json!({"timestamp": now - Duration::seconds(10), "params": {"update": {"sessionUpdate": "user_message_chunk", "content": {"text": "nested grok"}}}}),
            json!({"timestamp": now - Duration::seconds(4), "params": {"update": {"sessionUpdate": "agent_message_chunk", "responseId": "r1", "usage": {"inputTokens": 100, "outputTokens": 300, "totalTokens": 400}, "model": "grok-4"}}}),
        ],
    );

    // Claude subagent layout: ~/.claude/projects/<project>/<session>/subagents/agent-1.jsonl
    let claude_sub = paths
        .claude_dir
        .join("projects")
        .join("proj-c")
        .join("sess-parent")
        .join("subagents")
        .join("agent-sub1.jsonl");
    write_events(
        &claude_sub,
        &[
            json!({"timestamp": now - Duration::seconds(12), "type": "user", "message": {"role": "user", "content": "subagent task"}}),
            json!({"timestamp": now - Duration::seconds(6), "type": "assistant", "message": {"id": "msg_sub1", "model": "claude-sonnet-4", "stop_reason": "end_turn", "usage": {"input_tokens": 500, "output_tokens": 600}}}),
        ],
    );

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    let _ = fs::remove_dir_all(&tmp);

    assert!(
        snap.turns.iter().any(|t| t.provider_id == PROVIDER_GROK && t.session_id == "sess-uuid-1"),
        "expected nested depth-3 Grok session to be scanned"
    );
    assert!(
        snap.turns.iter().any(|t| t.provider_id == PROVIDER_CLAUDE && t.session_id == "agent-sub1"),
        "expected Claude subagent JSONL at depth 4 to be scanned"
    );
    assert!(snap.live_rate.measured_tok_s > 0.0);
}

#[test]
fn claude_system_stop_hook_turn_duration_and_refusal_end_generating_phase() {
    let now = Utc::now();
    for (label, extra_line) in [
        (
            "stop_hook_summary",
            json!({"timestamp": now - Duration::seconds(5), "type": "system", "subtype": "stop_hook_summary"}),
        ),
        (
            "turn_duration",
            json!({"timestamp": now - Duration::seconds(5), "type": "system", "subtype": "turn_duration", "durationMs": 4200}),
        ),
        (
            "api_error",
            json!({"timestamp": now - Duration::seconds(5), "type": "system", "subtype": "api_error"}),
        ),
        (
            "refusal",
            json!({"timestamp": now - Duration::seconds(5), "type": "assistant", "message": {"id": "m2", "stop_reason": "refusal", "usage": {"input_tokens": 10, "output_tokens": 5}}}),
        ),
    ] {
        let mut st = ClaudeFileState::new(format!("s-{label}"));
        let u = json!({"timestamp": now - Duration::seconds(10), "type": "user", "message": {"role": "user", "content": "hi"}});
        let a = json!({"timestamp": now - Duration::seconds(8), "type": "assistant", "message": {"id": "m1", "stop_reason": null, "usage": {"input_tokens": 10, "output_tokens": 10}}});
        st.process_line(u.to_string().as_bytes(), now);
        st.process_line(a.to_string().as_bytes(), now);
        assert_eq!(st.active_phase(), "generating", "{label} should be generating before stop");
        st.process_line(extra_line.to_string().as_bytes(), now);
        assert!(st.is_completed(), "{label} should mark turn completed");
        assert!(st.to_live_session(now).is_none(), "{label} must not emit phantom generating rate");
    }
}

#[test]
fn long_jsonl_lines_release_idle_storage_without_discarding_partial_events() {
    use std::io::Write;
    let path = std::env::temp_dir().join(format!("zgs-cursor-{}.jsonl", uuid::Uuid::new_v4()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    let bytes = vec![b'x'; 192 * 1024];
    file.write_all(&bytes).unwrap();
    let mut cursor = JsonlCursor::default();
    let (fd, len) = JsonlCursor::open(&path).unwrap();
    cursor.read(fd, len, |_| panic!("published an incomplete event"));
    assert_eq!(cursor.partial.len(), bytes.len());
    file.write_all(b"tail\nnext\nabc").unwrap();
    let (fd, len) = JsonlCursor::open(&path).unwrap();
    let mut count = 0;
    cursor.read(fd, len, |line| {
        match count {
            0 => {
                assert_eq!(&line[..bytes.len()], bytes);
                assert_eq!(&line[bytes.len()..], b"tail");
            }
            1 => assert_eq!(line, b"next"),
            _ => panic!("unexpected line"),
        }
        count += 1;
    });
    assert_eq!(count, 2);
    assert_eq!(cursor.partial, b"abc");
    assert!(cursor.partial.capacity() <= IDLE_LINE_CAPACITY);

    file.write_all(&vec![b'y'; MAX_LINE_BYTES + 1]).unwrap();
    let (fd, len) = JsonlCursor::open(&path).unwrap();
    cursor.read(fd, len, |_| panic!("overlong event"));
    assert!(cursor.discarding && cursor.partial.is_empty());
    assert!(cursor.partial.capacity() <= IDLE_LINE_CAPACITY);
    file.write_all(b"skip\nok\n").unwrap();
    let (fd, len) = JsonlCursor::open(&path).unwrap();
    cursor.read(fd, len, |line| { assert_eq!(line, b"ok"); count += 1; });
    assert_eq!(count, 3);
    drop(file);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn agy_early_model_resolves_from_conversation_db_and_falls_back_to_pending() {
    use crate::agy_db::test_helpers::{create_agy_test_db, step_meta_with_enum, tmb_with_enum};
    use crate::rate::PENDING_MODEL_LABEL;

    let tmp = std::env::temp_dir().join(format!("zgs-agy-early-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let convs_dir = paths.agy_dir.join("conversations");
    fs::create_dir_all(&convs_dir).unwrap();

    let now = Utc::now();
    let write_transcript = |cid: &str, body: &str| {
        let dir = paths.agy_dir.join("brain").join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("transcript.jsonl");
        fs::write(&file, body).unwrap();
        file
    };

    // 1. Settled donor session teaches enum 1535 -> gemini-4-neon-xhigh dynamically.
    let donor_cid = "donor-neon";
    let t_old = (now - Duration::seconds(40)).to_rfc3339();
    let t_done = (now - Duration::seconds(35)).to_rfc3339();
    write_transcript(
        donor_cid,
        &format!(
            "{}\n{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_old, "content": "hi"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t_done, "model": "gemini-4-neon-xhigh", "output_tokens": 120, "tool_calls": []}),
        ),
    );
    let neon_meta = step_meta_with_enum(1535);
    assert!(create_agy_test_db(&convs_dir.join(format!("{donor_cid}.db")), true, &[(1, 15, &neon_meta)], None));

    // 2. Active first-turn session with ONLY USER_INPUT in transcript, step_type=15 enum in DB -> Neon immediately!
    let fresh_cid = "fresh-step-enum";
    let t_fresh = (now - Duration::seconds(6)).to_rfc3339();
    let fresh_tf = write_transcript(
        fresh_cid,
        &format!(
            "{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_fresh, "content": "translate"})
        ),
    );
    assert!(create_agy_test_db(&convs_dir.join(format!("{fresh_cid}.db")), true, &[(1, 15, &neon_meta)], None));

    // 3. Active first-turn session whose DB only has trajectory_metadata_blob so far -> also resolves Neon!
    let tmb_cid = "fresh-tmb-only";
    write_transcript(
        tmb_cid,
        &format!(
            "{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_fresh, "content": "tmb"})
        ),
    );
    let neon_tmb = tmb_with_enum(1535);
    assert!(create_agy_test_db(&convs_dir.join(format!("{tmb_cid}.db")), false, &[(0, 14, b"\x08\x01")], Some(&neon_tmb)));

    // 4. Active first-turn session without a DB -> falls back cleanly to pending (never platform name "AGY").
    let unknown_cid = "fresh-no-db";
    write_transcript(
        unknown_cid,
        &format!(
            "{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_fresh, "content": "unknown"})
        ),
    );

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);

    assert_eq!(snap.live_rate.generating_count, 3);
    assert_eq!(snap.live_rate.active_models.len(), 2);
    assert_eq!(snap.live_rate.active_models[0].label, "Neon");
    assert_eq!(snap.live_rate.active_models[0].count, 2);
    assert!(!snap.live_rate.active_models[0].pending);
    assert_eq!(snap.live_rate.active_models[1].label, PENDING_MODEL_LABEL);
    assert_eq!(snap.live_rate.active_models[1].provider_id, PROVIDER_AGY);
    assert_eq!(snap.live_rate.active_models[1].count, 1);
    assert!(snap.live_rate.active_models[1].pending);
    assert!(snap.live_rate.active_models.iter().all(|m| m.label != "AGY"));

    let fresh_turn = snap.turns.iter().find(|t| t.session_id == fresh_cid).unwrap();
    assert_eq!(fresh_turn.model.as_deref(), Some("gemini-4-neon-xhigh"));

    // 5. Authoritative transcript PLANNER_RESPONSE overrides provisional early model.
    use std::io::Write;
    let t_reply = (now + Duration::seconds(2)).to_rfc3339();
    let mut f = fs::OpenOptions::new().append(true).open(&fresh_tf).unwrap();
    writeln!(
        f,
        "{}",
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "RUNNING", "created_at": t_reply, "model": "gemini-4-carbon-high", "output_tokens": 50, "tool_calls": []})
    )
    .unwrap();
    drop(f);

    let snap2 = scanner.refresh(&paths, now + Duration::seconds(3));
    let fresh_turn2 = snap2.turns.iter().find(|t| t.session_id == fresh_cid).unwrap();
    assert_eq!(fresh_turn2.model.as_deref(), Some("gemini-4-carbon-high"));
    assert!(snap2.live_rate.active_models.iter().any(|m| m.label == "Carbon" && m.count == 1));
    assert!(snap2.live_rate.active_models.iter().any(|m| m.label == "Neon" && m.count == 1));
    assert!(snap2.live_rate.active_models.iter().any(|m| m.pending && m.count == 1));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn agy_donor_dedup_reaches_older_model_on_first_pass_and_handles_24_burst_overflow() {
    use crate::agy_db::test_helpers::{create_agy_test_db, step_meta_with_enum};
    use std::time::{Duration as StdDuration, SystemTime};

    let tmp = std::env::temp_dir().join(format!("zgs-agy-dedup-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let convs_dir = paths.agy_dir.join("conversations");
    fs::create_dir_all(&convs_dir).unwrap();

    let now = Utc::now();
    let base_sys = SystemTime::now();
    let write_with_mtime = |cid: &str, body: &str, age_secs: u64| {
        let dir = paths.agy_dir.join("brain").join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("transcript.jsonl");
        fs::write(&file, body).unwrap();
        let mt = base_sys - StdDuration::from_secs(age_secs);
        let _ = fs::OpenOptions::new().write(true).open(&file).unwrap().set_modified(mt);
    };

    let neon_meta = step_meta_with_enum(1535);
    let carbon_meta = step_meta_with_enum(1427);

    // 1. 18 newer Neon donors + 1 older Carbon donor (#19) + 1 fresh Carbon USER_INPUT session:
    // Pass 1 MUST skip duplicate Neon donors after learning Neon once and resolve Carbon on the FIRST refresh!
    for i in 0..18 {
        let cid = format!("donor-neon-{i:02}");
        let ts = (now - Duration::seconds(20 + i as i64)).to_rfc3339();
        write_with_mtime(
            &cid,
            &format!(
                "{}\n{}\n",
                json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts}),
                json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": ts, "model": "gemini-4-neon-xhigh", "output_tokens": 50, "tool_calls": []}),
            ),
            20 + i as u64,
        );
        assert!(create_agy_test_db(&convs_dir.join(format!("{cid}.db")), true, &[(1, 15, &neon_meta)], None));
    }
    let ts_old = (now - Duration::seconds(90)).to_rfc3339();
    write_with_mtime(
        "donor-carbon-older",
        &format!(
            "{}\n{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_old}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": ts_old, "model": "gemini-4-carbon-high", "output_tokens": 50, "tool_calls": []}),
        ),
        90,
    );
    assert!(create_agy_test_db(&convs_dir.join("donor-carbon-older.db"), true, &[(1, 15, &carbon_meta)], None));

    let ts_fresh = (now - Duration::seconds(3)).to_rfc3339();
    write_with_mtime(
        "fresh-carbon",
        &format!("{}\n", json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_fresh})),
        3,
    );
    assert!(create_agy_test_db(&convs_dir.join("fresh-carbon.db"), true, &[(1, 15, &carbon_meta)], None));

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    assert_eq!(snap.live_rate.active_models.len(), 1);
    assert_eq!(snap.live_rate.active_models[0].label, "Carbon");
    assert_eq!(snap.live_rate.active_models[0].count, 1);
    assert!(!snap.live_rate.active_models[0].pending);
    // Verify donor dedup skipped the other 17 Neon DBs (only 1 Neon + 1 Carbon donor opened!)
    assert_eq!(scanner.agy_db_learned_counts.len(), 2);

    // 2. Cold-start 24-burst overflow fallback: 24 fresh USER_INPUT sessions fill MAX_SESSIONS_PER_PROVIDER,
    // while the settled donor sits at position #25. Pass 3 MUST resolve all 24 into Neon on tick 1!
    let tmp2 = std::env::temp_dir().join(format!("zgs-agy-burst-{}", uuid::Uuid::new_v4().simple()));
    let paths2 = isolated_paths(&tmp2);
    let convs2 = paths2.agy_dir.join("conversations");
    fs::create_dir_all(&convs2).unwrap();
    let write2 = |cid: &str, body: &str, age_secs: u64| {
        let dir = paths2.agy_dir.join("brain").join(cid).join(".system_generated").join("logs");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("transcript.jsonl");
        fs::write(&file, body).unwrap();
        let mt = base_sys - StdDuration::from_secs(age_secs);
        let _ = fs::OpenOptions::new().write(true).open(&file).unwrap().set_modified(mt);
    };
    for i in 0..MAX_SESSIONS_PER_PROVIDER {
        let cid = format!("burst-{i:02}");
        write2(
            &cid,
            &format!("{}\n", json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_fresh})),
            2 + i as u64,
        );
        assert!(create_agy_test_db(&convs2.join(format!("{cid}.db")), true, &[(1, 15, &neon_meta)], None));
    }
    write2(
        "overflow-donor-25",
        &format!(
            "{}\n{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_old}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": ts_old, "model": "gemini-4-neon-xhigh", "output_tokens": 80, "tool_calls": []}),
        ),
        120,
    );
    assert!(create_agy_test_db(&convs2.join("overflow-donor-25.db"), true, &[(1, 15, &neon_meta)], None));

    let mut scanner2 = UnifiedConversationScanner::new();
    let snap_burst = scanner2.refresh(&paths2, now);
    assert_eq!(snap_burst.live_rate.generating_count, MAX_SESSIONS_PER_PROVIDER);
    assert_eq!(snap_burst.live_rate.active_models.len(), 1);
    assert_eq!(snap_burst.live_rate.active_models[0].label, "Neon");
    assert_eq!(snap_burst.live_rate.active_models[0].count, MAX_SESSIONS_PER_PROVIDER);
    assert!(!snap_burst.live_rate.active_models[0].pending);

    let _ = fs::remove_dir_all(&tmp);
    let _ = fs::remove_dir_all(&tmp2);
}

#[test]
fn agy_finish_terminal_tool_completes_turn_without_phantom_generating() {
    let now = Utc::now();
    let mut st = AgyFileState::new("agy-finish-worker".into());

    // Turn 1: USER_INPUT -> PLANNER_RESPONSE(finish, 150 tok) -> GENERIC:DONE => completed, 0 generating!
    let t0 = now - Duration::seconds(12);
    let t1 = now - Duration::seconds(10);
    let t2 = now - Duration::seconds(7);
    for ev in [
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t0.to_rfc3339(), "content": "shard 1"}),
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t1.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 150, "tool_calls": [{"name": "finish", "args": {"result": "{}"}}]}),
        json!({"step_index": 2, "type": "GENERIC", "status": "DONE", "created_at": t2.to_rfc3339()}),
    ] {
        st.process_line(ev.to_string().as_bytes(), t2, now, true);
    }
    assert_eq!(st.phase, "completed");
    assert!(st.to_live_session(now).is_none(), "finished subagent must not inflate generating/in-flight");
    let turn1 = st.to_turn(now).unwrap();
    assert!(turn1.completed);
    let rate1 = compute_live_rate(&st.samples, &[], now);
    assert!((rate1.measured_tok_s - 5.0).abs() < 0.05, "completed finish turn still records confirmed 150/30 tok/s");
    assert_eq!(rate1.generating_count, 0);
    assert!(rate1.active_models.is_empty());

    // Turn 2: subsequent USER_INPUT resumes normally, and non-finish tool (run_command) still returns to generating!
    let t3 = now - Duration::seconds(5);
    let t4 = now - Duration::seconds(4);
    let t5 = now - Duration::seconds(2);
    for ev in [
        json!({"step_index": 3, "type": "USER_INPUT", "status": "DONE", "created_at": t3.to_rfc3339(), "content": "shard 2"}),
        json!({"step_index": 4, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t4.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 30, "tool_calls": [{"name": "run_command"}]}),
        json!({"step_index": 5, "type": "GENERIC", "status": "DONE", "created_at": t5.to_rfc3339()}),
    ] {
        st.process_line(ev.to_string().as_bytes(), t5, now, true);
    }
    assert_eq!(st.phase, "generating");
    assert!(st.to_live_session(now).is_some());
}

#[test]
fn multi_instance_cockpit_agy_roots_scan_turns_db_enums_and_ledger_without_double_counting() {
    use crate::agy_db::test_helpers::{create_agy_test_db, step_meta_with_enum};
    use crate::ledger::UnifiedTokenLedger;

    let tmp = std::env::temp_dir().join(format!("zgs-multi-agy-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    fs::create_dir_all(&paths.data_dir).unwrap();

    let inst_a = paths
        .cockpit_agy_root
        .join("11111111-1111-1111-1111-111111111111")
        .join(".gemini")
        .join("antigravity");
    let inst_b = paths
        .cockpit_agy_root
        .join("22222222-2222-2222-2222-222222222222")
        .join(".gemini")
        .join("antigravity");

    let now = Utc::now();
    let t_donor_0 = now - Duration::seconds(20);
    let t_donor_1 = now - Duration::seconds(15);
    let t_live = now - Duration::seconds(5);

    // Instance A: settled donor conversation + DB mapping enum 1599 -> "gemini-4-carbon-high"
    let donor_tr = inst_a
        .join("brain")
        .join("conv-donor")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(donor_tr.parent().unwrap()).unwrap();
    fs::create_dir_all(inst_a.join("conversations")).unwrap();
    let donor_lines = [
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_donor_0.to_rfc3339(), "content": "donor task"}),
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t_donor_1.to_rfc3339(), "model": "gemini-4-carbon-high", "input_tokens": 1000, "output_tokens": 250}),
    ]
    .map(|v| v.to_string())
    .join("\n")
        + "\n";
    fs::write(&donor_tr, &donor_lines).unwrap();
    let m1599 = step_meta_with_enum(1599);
    assert!(create_agy_test_db(
        &inst_a.join("conversations").join("conv-donor.db"),
        true,
        &[(1, 15, &m1599)],
        None,
    ));

    // Also place an older/shorter copy of `conv-donor` in default `paths.agy_dir` to ensure deduplication.
    let dup_tr = paths
        .agy_dir
        .join("brain")
        .join("conv-donor")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(dup_tr.parent().unwrap()).unwrap();
    fs::write(
        &dup_tr,
        format!("{}\n", json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_donor_0.to_rfc3339(), "content": "dup"})),
    )
    .unwrap();

    // Instance B: active generating conversation (USER_INPUT only) whose early DB records enum 1599!
    let live_tr = inst_b
        .join("brain")
        .join("conv-live-b")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(live_tr.parent().unwrap()).unwrap();
    fs::create_dir_all(inst_b.join("conversations")).unwrap();
    fs::write(
        &live_tr,
        format!("{}\n", json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_live.to_rfc3339(), "content": "live carbon"})),
    )
    .unwrap();
    assert!(create_agy_test_db(
        &inst_b.join("conversations").join("conv-live-b.db"),
        true,
        &[(1, 15, &m1599)],
        None,
    ));

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh_enabled(&paths, now, [false, true, false, false]);
    assert_eq!(snap.turns.len(), 2, "must discover turns across CockpitTools-Antigravity instances without duplicate conv_id");
    let live_turn = snap.turns.iter().find(|t| t.session_id == "conv-live-b").unwrap();
    assert_eq!(
        live_turn.model.as_deref(),
        Some("gemini-4-carbon-high"),
        "early DB enum in instance B must learn from donor DB in instance A"
    );

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let summary = ledger.refresh(now);
    let agy_share = summary
        .periods
        .get("all")
        .and_then(|rows| rows.iter().find(|p| p.provider_id == "agy"))
        .expect("agy provider share");
    assert_eq!(
        agy_share.tokens, 1250,
        "external ledger must aggregate isolated instance tokens without double counting"
    );
    assert_eq!(summary.all_time_total, 1250);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn codex_giant_base64_tool_output_early_skips_without_buffering_and_preserves_call_id_tracking() {
    use std::io::Write;
    let tmp = std::env::temp_dir().join(format!("zgs-giant-b64-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).unwrap();
    let path = tmp.join("rollout-giant.jsonl");
    let now = DateTime::parse_from_rfc3339("2026-12-29T10:00:30Z").unwrap().with_timezone(&Utc);

    let giant_b64 = "A".repeat(3_500_000); // 3.5 MiB single-line base64 output (like the real crash!)
    let mut f = File::create(&path).unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:00.000Z","type":"event_msg","payload":{{"type":"task_started","turn_id":"t_giant"}}}}"#).unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:04.000Z","type":"response_item","payload":{{"type":"custom_tool_call","call_id":"call_img_1"}}}}"#).unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:04.001Z","type":"response_item","payload":{{"type":"custom_tool_call","call_id":"call_img_2"}}}}"#).unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:04.010Z","type":"token_usage_record","payload":{{"response_id":"r1","model":"gpt-6.3-astra","usage":{{"output_tokens":400}}}}}}"#).unwrap();
    // Output 1 has call_id BEFORE the 3.5 MiB base64 payload -> must early-skip at 64 KiB and keep call_img_2 pending!
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:08.000Z","type":"response_item","payload":{{"type":"custom_tool_call_output","call_id":"call_img_1","output":"data:image/png;base64,{giant_b64}"}}}}"#).unwrap();
    drop(f);

    let mut st = CodexFileState::new("giant-1".into(), tmp.clone(), "Codex".into());
    st.cursor.full_history = true;
    st.poll_file(&path, now);
    assert_eq!(st.phase, "tools", "call_img_2 is still pending after call_img_1 returned");
    assert_eq!(st.pending_tool_calls.len(), 1);
    assert!(st.pending_tool_calls.contains("call_img_2"));
    assert!(st.cursor.partial.capacity() <= IDLE_LINE_CAPACITY);

    // Output 2 puts a 100 KiB output field BEFORE call_id -> must fall back safely and still match call_img_2!
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let pad = "B".repeat(100 * 1024);
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:12.000Z","type":"response_item","payload":{{"type":"custom_tool_call_output","output":"{pad}","call_id":"call_img_2"}}}}"#).unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-29T10:00:17.000Z","type":"token_usage_record","payload":{{"response_id":"r2","model":"gpt-6.3-astra","usage":{{"output_tokens":500}}}}}}"#).unwrap();
    drop(f);

    st.poll_file(&path, now);
    assert!(st.pending_tool_calls.is_empty());
    assert_eq!(st.samples.len(), 2);
    assert!((st.samples[1].duration_secs() - 5.0).abs() < 0.05);
    assert_eq!(st.turn_output, 900);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn jsonl_cursor_fallible_limit_discards_overlong_without_corrupting_next_line() {
    use std::io::Write;
    let tmp = std::env::temp_dir().join(format!("zgs-cursor-oom-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).unwrap();
    let path = tmp.join("oom.jsonl");
    let mut f = File::create(&path).unwrap();
    writeln!(f, "ok1").unwrap();
    writeln!(f, "{}", "Z".repeat(200_000)).unwrap();
    writeln!(f, "ok2").unwrap();
    drop(f);

    let mut cursor = JsonlCursor::default();
    let (fd, len) = JsonlCursor::open(&path).unwrap();
    let mut lines = Vec::new();
    cursor.read_events(fd, len, 1024, |ev| match ev {
        CursorInput::Line(b) => {
            lines.push(String::from_utf8_lossy(b).into_owned());
            false
        }
        CursorInput::GiantPrefix(_) => false,
    });
    assert_eq!(lines, vec!["ok1", "ok2"]);
    assert!(!cursor.discarding);
    assert!(cursor.partial.is_empty());
    assert!(cursor.partial.capacity() <= IDLE_LINE_CAPACITY);

    // Direct fallible try_extend_bounded rejection check (max_bytes & overflow)
    let mut scratch = Vec::new();
    assert!(!try_extend_bounded(&mut scratch, b"abcd", 3));
    assert!(scratch.is_empty());

    // Non-skippable large line (>512 KiB) must invoke GiantPrefix EXACTLY ONCE (never O(N^2))!
    let big_path = tmp.join("non-skippable.jsonl");
    let big_line = "N".repeat(512 * 1024);
    fs::write(&big_path, format!("{big_line}\nnext\n")).unwrap();
    let mut big_cursor = JsonlCursor::default();
    let (bfd, blen) = JsonlCursor::open(&big_path).unwrap();
    let mut giant_probes = 0usize;
    let mut seen_lens = Vec::new();
    big_cursor.read_events(bfd, blen, MAX_LINE_BYTES, |ev| match ev {
        CursorInput::Line(b) => {
            seen_lens.push(b.len());
            false
        }
        CursorInput::GiantPrefix(_) => {
            giant_probes += 1;
            false
        }
    });
    assert_eq!(giant_probes, 1, "GiantPrefix must be probed at most once per line");
    assert_eq!(seen_lens, vec![512 * 1024, 4]);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn collect_recent_jsonl_prunes_old_date_dirs_with_margin_and_descends_non_date_dirs() {
    let tmp = std::env::temp_dir().join(format!("zgs-date-prune-{}", uuid::Uuid::new_v4().simple()));
    let sessions = tmp.join("sessions");

    let now = Utc::now();
    let cutoff = now - Duration::days(7);
    let inside_margin = cutoff - Duration::days(1); // within 2-day margin -> visited!
    let old_day = cutoff - Duration::days(5);       // strictly outside 2-day margin -> pruned!

    let mk = |p: &Path| {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"{\"ok\":true}\n").unwrap();
    };

    let p_today = sessions
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string())
        .join("today.jsonl");
    let p_margin = sessions
        .join(inside_margin.format("%Y").to_string())
        .join(inside_margin.format("%m").to_string())
        .join(inside_margin.format("%d").to_string())
        .join("margin.jsonl");
    let p_old_day = sessions
        .join(old_day.format("%Y").to_string())
        .join(old_day.format("%m").to_string())
        .join(old_day.format("%d").to_string())
        .join("old-day-fresh-mtime.jsonl");
    let p_old_year = sessions
        .join("2020")
        .join("01")
        .join("01")
        .join("old-year-fresh-mtime.jsonl");
    let p_non_date = sessions
        .join("custom-project")
        .join("subagents")
        .join("agent-1.jsonl");
    let p_non_date_numeric_sub = sessions
        .join("custom-project")
        .join("2020")
        .join("agent-2020.jsonl");
    let p_zst = sessions
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string())
        .join("archive.jsonl.zst");

    for p in [&p_today, &p_margin, &p_old_day, &p_old_year, &p_non_date, &p_non_date_numeric_sub, &p_zst] {
        mk(p);
    }

    let mut found = HashSet::new();
    collect_recent_jsonl(&sessions, cutoff, None, 4, &mut |p, _, _| {
        found.insert(p);
    });

    assert!(found.contains(&p_today), "today dir must be scanned");
    assert!(found.contains(&p_margin), "date dir within 2-day margin must be scanned");
    assert!(found.contains(&p_non_date), "non-date dirs must always be descended");
    assert!(
        found.contains(&p_non_date_numeric_sub),
        "numeric subdir inside a non-date tree must never be date-pruned"
    );
    assert!(!found.contains(&p_old_day), "YYYY/MM/DD older than cutoff-2d must be pruned");
    assert!(!found.contains(&p_old_year), "YYYY older than cutoff-2d must be pruned");
    assert!(!found.contains(&p_zst), ".zst archives must be skipped");

    // MIN_UTC (full codex_history export) disables pruning completely
    let mut all_found = HashSet::new();
    collect_recent_jsonl(&sessions, DateTime::<Utc>::MIN_UTC, None, 4, &mut |p, _, _| {
        all_found.insert(p);
    });
    assert!(all_found.contains(&p_old_year));
    assert!(all_found.contains(&p_old_day));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn scanner_decoupled_agy_discovery_polls_active_sessions_and_caches_cold_dirs() {
    use std::io::Write;
    let tmp = std::env::temp_dir().join(format!("zgs-agy-cache-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let now = Utc::now();

    // 1 hot conversation + 5 old cold conversations (>30d mtime)
    let hot_tr = paths
        .agy_dir
        .join("brain")
        .join("conv-hot")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(hot_tr.parent().unwrap()).unwrap();
    let t0 = (now - Duration::seconds(10)).to_rfc3339();
    fs::write(
        &hot_tr,
        format!("{}\n", json!({"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":t0,"content":"hot"})),
    )
    .unwrap();

    let old_sys = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
    for i in 0..5 {
        let tr = paths
            .agy_dir
            .join("brain")
            .join(format!("conv-cold-{i}"))
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        fs::create_dir_all(tr.parent().unwrap()).unwrap();
        fs::write(&tr, b"{\"step_index\":0,\"type\":\"USER_INPUT\"}\n").unwrap();
        fs::OpenOptions::new().write(true).open(&tr).unwrap().set_modified(old_sys).unwrap();
    }

    let mut scanner = UnifiedConversationScanner::new();
    let snap1 = scanner.refresh_enabled(&paths, now, [false, true, false, false]);
    assert_eq!(snap1.turns.len(), 1);
    assert_eq!(scanner.agy_cold_dirs.len(), 5, "historical AGY dirs should be classified cold");

    // 2s later (within 20s discovery cache): appending to hot transcript is picked up immediately!
    let mut f = fs::OpenOptions::new().append(true).open(&hot_tr).unwrap();
    writeln!(
        f,
        "{}",
        json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":(now - Duration::seconds(2)).to_rfc3339(),"model":"gemini-4-neon","output_tokens":300,"tool_calls":[]})
    )
    .unwrap();
    drop(f);

    let snap2 = scanner.refresh_enabled(&paths, now + Duration::seconds(2), [false, true, false, false]);
    assert_eq!(snap2.turns.len(), 1);
    assert_eq!(snap2.turns[0].output_tokens, 300);

    // Newborn brain/<id> dir created empty before transcript.jsonl appears must surface on the next 2s tick!
    let newborn_dir = paths.agy_dir.join("brain").join("conv-newborn");
    fs::create_dir_all(newborn_dir.join(".system_generated").join("logs")).unwrap();
    // Tick 3 (at +21s, triggering periodic discovery deterministically) sees empty newborn dir -> tracked in agy_pending_newborn!
    let snap3 = scanner.refresh_enabled(&paths, now + Duration::seconds(21), [false, true, false, false]);
    assert_eq!(snap3.turns.len(), 1);
    assert_eq!(scanner.agy_pending_newborn.len(), 1);
    // Transcript appears 2s later without changing brain/ dir mtime -> Tick 4 (+23s, well inside 20s cache) discovers immediately!
    fs::write(
        newborn_dir.join(".system_generated").join("logs").join("transcript.jsonl"),
        format!(
            "{}\n",
            json!({"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":(now + Duration::seconds(22)).to_rfc3339(),"content":"newborn"})
        ),
    )
    .unwrap();
    let snap4 = scanner.refresh_enabled(&paths, now + Duration::seconds(23), [false, true, false, false]);
    assert!(
        snap4.turns.iter().any(|t| t.session_id == "conv-newborn"),
        "newborn AGY dir whose transcript appears 2s later must be discovered on the very next tick"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn agy_db_timings_fix_multitool_inflation_notool_idle_wait_and_populate_ttft() {
    use crate::agy_db::test_helpers::{
        create_agy_test_db_with_status, step_meta_with_timing, tool_meta_with_completed_at,
    };

    let now = Utc::now();
    let tmp = std::env::temp_dir().join(format!("zgs-agy-db-timing-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let conv_id = "neon-multitool";
    let convs_dir = paths.agy_dir.join("conversations");
    let logs_dir = paths.agy_dir.join("brain").join(conv_id).join(".system_generated").join("logs");
    fs::create_dir_all(&convs_dir).unwrap();
    fs::create_dir_all(&logs_dir).unwrap();

    // Multi-tool PLANNER_RESPONSE: real duration 78.9s (14,420 tok => ~182.8 tok/s), TTFT = 11.2s.
    // Tool #1 was streamed at +23s (old bug computed 14,420 / 23 = 627 tok/s!).
    // Tool #4 completed execution at +85.4s (so next generating phase starts at +85.4s, not +78s).
    let p_start = now - Duration::milliseconds(95_000);
    let p_ft = p_start + Duration::milliseconds(11_200);
    let p_end = p_start + Duration::milliseconds(78_900);
    let t1_created = p_start + Duration::seconds(23);
    let t4_created = p_start + Duration::seconds(78);
    let t4_done = p_start + Duration::milliseconds(85_400);

    // Also include an earlier no-tool reply (step 1) followed 120s later by SYSTEM_MESSAGE,
    // whose real DB duration was 10.0s (600 tok => 60 tok/s, NOT 5 tok/s!).
    let nt_start = now - Duration::seconds(260);
    let nt_ft = nt_start + Duration::seconds(4);
    let nt_end = nt_start + Duration::seconds(10);

    let meta_nt = step_meta_with_timing(1535, nt_start, Some(nt_ft), nt_end);
    let meta_mt = step_meta_with_timing(1535, p_start, Some(p_ft), p_end);
    let meta_t4 = tool_meta_with_completed_at(t4_created, t4_done);
    assert!(create_agy_test_db_with_status(
        &convs_dir.join(format!("{conv_id}.db")),
        true,
        &[
            (1, 15, 3, &meta_nt),
            (10, 15, 3, &meta_mt),
            (14, 132, 3, &meta_t4),
        ],
        None,
    ));

    let transcript = logs_dir.join("transcript.jsonl");
    write_events(
        &transcript,
        &[
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (nt_start - Duration::seconds(1)).to_rfc3339(), "content": "check"}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": nt_start.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 600, "tool_calls": []}),
            json!({"step_index": 2, "type": "SYSTEM_MESSAGE", "status": "DONE", "created_at": (nt_start + Duration::seconds(120)).to_rfc3339()}),
            json!({"step_index": 10, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": p_start.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 14420, "tool_calls": [{"name":"update_steps"},{"name":"update_focus"},{"name":"write_file"},{"name":"write_file"}]}),
            json!({"step_index": 11, "type": "GENERIC", "status": "DONE", "created_at": t1_created.to_rfc3339()}),
            json!({"step_index": 12, "type": "GENERIC", "status": "DONE", "created_at": t1_created.to_rfc3339()}),
            json!({"step_index": 13, "type": "GENERIC", "status": "DONE", "created_at": (p_start + Duration::seconds(64)).to_rfc3339()}),
            json!({"step_index": 14, "type": "GENERIC", "status": "DONE", "created_at": t4_created.to_rfc3339()}),
        ],
    );

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    let turn = snap.turns.iter().find(|t| t.session_id == conv_id).expect("neon turn");
    let expected_spd = 14420.0 / 78.9;
    let got_spd = turn.last_response_tok_s.expect("last_response_tok_s");
    assert!(
        (got_spd - expected_spd).abs() < 0.5,
        "DB timing must yield ~{expected_spd:.1} tok/s instead of 627 tok/s (got {got_spd:.1})"
    );
    assert!(
        (turn.first_token_seconds.expect("AGY TTFT") - 11.2).abs() < 0.05,
        "DB f6-f1 must populate AGY TTFT"
    );
    assert_eq!(turn.phase, "generating");
    // Step 10 ended 16.1s ago, so it overlaps the 30s window by 13.9s -> confirmed ~= 14420*(13.9/78.9)/30 = 84.7 tok/s!
    assert!(
        turn.confirmed_tok_s > 80.0 && turn.confirmed_tok_s < 90.0,
        "multi-tool sample must overlap current 30s window using DB end (got {:.1})",
        turn.confirmed_tok_s
    );
    // Step 1 (no-tool followed 120s later by SYSTEM_MESSAGE) must have exact 10.0s DB duration (60 tok/s)!
    let st = scanner.agy.get(&transcript).expect("agy state");
    let s1 = st.samples.iter().find(|s| s.sample_key.as_deref() == Some("step-1")).expect("step-1");
    assert!((s1.duration_secs() - 10.0).abs() < 0.05, "step-1 must use exact 10s DB duration");
    // Tool #4 completion (`f8 = t4_done`) must refine live generating phase_started_at!
    let live = st.to_live_session(now).expect("generating live session");
    assert_eq!(live.phase_started_at, Some(t4_done));
    assert!(!convs_dir.join(format!("{conv_id}.db-wal")).exists());
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn agy_multitool_fallback_without_db_uses_last_tool_and_parallel_tool_barrier() {
    let now = Utc::now();
    let t0 = now - Duration::seconds(60);
    let mut st = AgyFileState::new("no-db-multitool".into());

    // Emit PLANNER_RESPONSE with 3 parallel tools
    st.process_line(
        format!(
            r#"{{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"{}","content":"edit"}}"#,
            (t0 - Duration::seconds(1)).to_rfc3339()
        )
        .as_bytes(),
        t0,
        now,
        true,
    );
    st.process_line(
        format!(
            r#"{{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon-xhigh","output_tokens":9000,"tool_calls":[{{"name":"update_steps"}},{{"name":"update_focus"}},{{"name":"write_file"}}]}}"#,
            t0.to_rfc3339()
        )
        .as_bytes(),
        t0 + Duration::seconds(10),
        now,
        true,
    );
    assert_eq!(st.phase, "tools");

    // Tool #1 and #2 finish at +10s -> phase MUST stay "tools" (parallel barrier!)
    for (idx, ts) in [(2, t0 + Duration::seconds(10)), (3, t0 + Duration::seconds(10))] {
        st.process_line(
            format!(r#"{{"step_index":{idx},"type":"GENERIC","status":"DONE","created_at":"{}"}}"#, ts.to_rfc3339())
                .as_bytes(),
            ts,
            now,
            true,
        );
        assert_eq!(st.phase, "tools", "must stay in tools until all 3 parallel tools complete");
    }

    // Tool #3 finishes at +50s (created at +50s, file_mtime at +55s) -> now enters generating,
    // and step-1 duration uses LAST tool (+50s => 180 tok/s, NOT +10s => 900 tok/s)!
    let t3_created = t0 + Duration::seconds(50);
    let t3_done = t0 + Duration::seconds(55);
    st.process_line(
        format!(
            r#"{{"step_index":4,"type":"GENERIC","status":"DONE","created_at":"{}"}}"#,
            t3_created.to_rfc3339()
        )
        .as_bytes(),
        t3_done,
        now,
        true,
    );
    assert_eq!(st.phase, "generating");
    let sample = st.samples.iter().find(|s| s.sample_key.as_deref() == Some("step-1")).expect("step-1");
    assert!(
        (sample.duration_secs() - 50.0).abs() < 0.2,
        "multi-tool fallback must use last tool created_at (50s, got {}s)",
        sample.duration_secs()
    );
    assert!((sample.avg_tok_per_sec() - 180.0).abs() < 1.0);
    let live = st.to_live_session(now).expect("generating live session");
    assert_eq!(
        live.phase_started_at,
        Some(t3_done),
        "live generating phase_started_at must not backdate before tool completion"
    );

    // Cold-start no-DB tc=0 reply (100 tok) followed 80s later by SYSTEM_MESSAGE must be rejected
    let mut cold = AgyFileState::new("no-db-cold-wait".into());
    cold.process_line(
        format!(
            r#"{{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"{}","model":"gemini-4-neon-xhigh","output_tokens":100,"tool_calls":[]}}"#,
            (now - Duration::seconds(100)).to_rfc3339()
        )
        .as_bytes(),
        now - Duration::seconds(20),
        now,
        false,
    );
    cold.process_line(
        format!(
            r#"{{"step_index":2,"type":"SYSTEM_MESSAGE","status":"DONE","created_at":"{}"}}"#,
            (now - Duration::seconds(20)).to_rfc3339()
        )
        .as_bytes(),
        now - Duration::seconds(20),
        now,
        false,
    );
    assert!(
        cold.samples.is_empty(),
        "no-DB cold tc=0 reply followed by 80s idle gap must not fabricate 1.25 tok/s"
    );
}

#[test]
fn agy_replay_stale_tool_partial_db_finish_ttft_and_zombie_rejection_guards() {
    use crate::agy_db::test_helpers::{
        create_agy_test_db_with_status, step_meta_with_timing, tool_meta_with_completed_at,
    };

    let now = Utc::now();
    let t0 = now - Duration::seconds(40);

    // 1) P0-2a: PLANNER_RESPONSE(output=0, tc=1) -> GENERIC:DONE -> PLANNER_RESPONSE(output=5000) replay
    // must NOT reset tool barrier or trap phase back in "tools"!
    let mut st = AgyFileState::new("replay-0".into());
    for ev in [
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (t0 - Duration::seconds(1)).to_rfc3339(), "content": "run"}),
        json!({"step_index": 10, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 0, "tool_calls": [{"name": "read_file"}]}),
        json!({"step_index": 11, "type": "GENERIC", "status": "DONE", "created_at": (t0 + Duration::seconds(5)).to_rfc3339()}),
        json!({"step_index": 10, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 5000, "tool_calls": [{"name": "read_file"}]}),
    ] {
        st.process_line(ev.to_string().as_bytes(), t0 + Duration::seconds(6), now, true);
    }
    assert_eq!(st.phase, "generating", "late DONE replay must not re-trap session in tools");

    // 2) P1-1: stale tool completion (step 3 < latest_planner_step 20) must NOT advance step 20's tool barrier!
    let mut st2 = AgyFileState::new("stale-tool".into());
    for ev in [
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (t0 - Duration::seconds(1)).to_rfc3339(), "content": "bg"}),
        json!({"step_index": 20, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 1000, "tool_calls": [{"name": "a"}, {"name": "b"}]}),
        json!({"step_index": 3, "type": "GENERIC", "status": "DONE", "created_at": (t0 + Duration::seconds(2)).to_rfc3339()}),
        json!({"step_index": 21, "type": "GENERIC", "status": "DONE", "created_at": (t0 + Duration::seconds(5)).to_rfc3339()}),
    ] {
        st2.process_line(ev.to_string().as_bytes(), t0 + Duration::seconds(5), now, true);
    }
    assert_eq!(st2.phase, "tools", "stale step 3 completion must not satisfy step 20's 2-tool barrier");

    // 3) P1-2, P1-4, P1-6: DB reconciliation handles partial tool timings without backdating phase_started_at,
    // preserves TTFT across trailing `finish` (output=0), and purges provisional sample when DB shows >900s!
    let tmp = std::env::temp_dir().join(format!("zgs-agy-audit-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let cid = "audit-db";
    let convs_dir = paths.agy_dir.join("conversations");
    let logs_dir = paths.agy_dir.join("brain").join(cid).join(".system_generated").join("logs");
    fs::create_dir_all(&convs_dir).unwrap();
    fs::create_dir_all(&logs_dir).unwrap();

    // Step 10: valid 20s call with 6.5s TTFT; Step 11 (DONE at +25s) and Step 12 (still running/missing in DB!)
    let s10_start = now - Duration::seconds(50);
    let s10_ft = s10_start + Duration::milliseconds(6500);
    let s10_end = s10_start + Duration::seconds(20);
    let s11_done = s10_start + Duration::seconds(25);
    let s12_file_done = s10_start + Duration::seconds(45);
    // Step 5: DB shows 950s (> 900s ceiling) -> any provisional sample must be purged!
    let s5_start = now - Duration::seconds(1100);
    let s5_end = s5_start + Duration::seconds(950);

    let m5 = step_meta_with_timing(1535, s5_start, None, s5_end);
    let m10 = step_meta_with_timing(1535, s10_start, Some(s10_ft), s10_end);
    let m11 = tool_meta_with_completed_at(s10_end, s11_done);
    assert!(create_agy_test_db_with_status(
        &convs_dir.join(format!("{cid}.db")),
        true,
        &[
            (5, 15, 3, &m5),
            (10, 15, 3, &m10),
            (11, 132, 3, &m11),
        ],
        None,
    ));

    let tr = logs_dir.join("transcript.jsonl");
    write_events(
        &tr,
        &[
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (s5_start - Duration::seconds(1)).to_rfc3339(), "content": "audit"}),
            json!({"step_index": 5, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": s5_start.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 5000, "tool_calls": [{"name": "x"}]}),
            json!({"step_index": 6, "type": "GENERIC", "status": "DONE", "created_at": (s5_start + Duration::seconds(10)).to_rfc3339()}),
            json!({"step_index": 10, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": s10_start.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 2000, "tool_calls": [{"name": "a"}, {"name": "b"}]}),
            json!({"step_index": 11, "type": "GENERIC", "status": "DONE", "created_at": s10_end.to_rfc3339()}),
            json!({"step_index": 12, "type": "GENERIC", "status": "ERROR", "created_at": s12_file_done.to_rfc3339()}),
        ],
    );
    let f = std::fs::OpenOptions::new().write(true).open(&tr).unwrap();
    f.set_modified(std::time::SystemTime::from(s12_file_done)).unwrap();

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    let st_db = scanner.agy.get(&tr).expect("db state");
    assert!(
        st_db.samples.iter().all(|s| s.sample_key.as_deref() != Some("step-5")),
        "DB >900s step must purge provisional 10s sample from samples"
    );
    let live = st_db.to_live_session(now).expect("generating after tools");
    assert!(
        live.phase_started_at.expect("phase_started_at") >= s12_file_done,
        "partial DB tool_timings (only step 11) must NOT pull phase_started_at backward from step 12 ({:?} < {:?})",
        live.phase_started_at,
        s12_file_done
    );
    let turn = snap.turns.iter().find(|t| t.session_id == cid).expect("turn");
    assert!((turn.first_token_seconds.expect("TTFT") - 6.5).abs() < 0.05);

    // Append trailing `finish` step (output_tokens=0) -> cold start must STILL preserve step 10's 6.5s TTFT!
    let mut raw = fs::read_to_string(&tr).unwrap();
    raw.push_str(&format!(
        "{}\n{}\n",
        json!({"step_index": 13, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": (now - Duration::seconds(2)).to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 0, "tool_calls": [{"name": "finish"}]}),
        json!({"step_index": 14, "type": "GENERIC", "status": "DONE", "created_at": (now - Duration::seconds(1)).to_rfc3339()}),
    ));
    fs::write(&tr, raw).unwrap();
    let cold_snap = UnifiedConversationScanner::new().refresh(&paths, now);
    let cold_turn = cold_snap.turns.iter().find(|t| t.session_id == cid).expect("cold finish turn");
    assert!(cold_turn.completed);
    assert!(
        (cold_turn.first_token_seconds.expect("cold TTFT across finish") - 6.5).abs() < 0.05,
        "cold start on finish-ended turn must keep step 10 TTFT"
    );

    // 4) Round 2 P1-1 & P1-2: RUNNING->DONE replay after tool finished keeps generating (and finish keeps completed),
    // and duplicate GENERIC:DONE replay while generating never overwrites phase_started_at!
    let mut r2 = AgyFileState::new("r2-running-done".into());
    let rt0 = now - Duration::seconds(50);
    let rt_tool = rt0 + Duration::seconds(10);
    let rt_dup = rt0 + Duration::seconds(40);
    r2.process_line(
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (rt0 - Duration::seconds(1)).to_rfc3339(), "content": "r2"}).to_string().as_bytes(),
        rt0,
        now,
        true,
    );
    r2.process_line(
        json!({"step_index": 40, "type": "PLANNER_RESPONSE", "status": "RUNNING", "created_at": rt0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 0, "tool_calls": [{"name": "read_file"}]}).to_string().as_bytes(),
        rt0,
        now,
        true,
    );
    r2.process_line(
        json!({"step_index": 41, "type": "GENERIC", "status": "DONE", "created_at": rt_tool.to_rfc3339()}).to_string().as_bytes(),
        rt_tool,
        now,
        true,
    );
    assert_eq!(r2.phase, "generating");
    r2.process_line(
        json!({"step_index": 40, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": rt0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 1000, "tool_calls": [{"name": "read_file"}]}).to_string().as_bytes(),
        rt_tool + Duration::seconds(1),
        now,
        true,
    );
    assert_eq!(r2.phase, "generating", "RUNNING->DONE replay after tool finished must NOT flip back to tools");
    let s40 = r2.samples.iter().find(|s| s.sample_key.as_deref() == Some("step-40")).expect("step-40 finalized");
    assert!((s40.duration_secs() - 10.0).abs() < 0.2, "step-40 must retain tool timestamp (10s)");
    // Duplicate GENERIC:DONE replay 30s later must NOT clobber phase_started_at!
    let orig_phase_start = r2.to_live_session(now).expect("live").phase_started_at;
    r2.process_line(
        json!({"step_index": 41, "type": "GENERIC", "status": "DONE", "created_at": rt_tool.to_rfc3339()}).to_string().as_bytes(),
        rt_dup,
        now,
        true,
    );
    assert_eq!(
        r2.to_live_session(now).expect("live after dup").phase_started_at,
        orig_phase_start,
        "duplicate GENERIC:DONE replay while generating must not wipe in-flight phase_started_at"
    );

    // Same RUNNING->DONE pattern for terminal `finish` tool must stay "completed"!
    let mut r2_fin = AgyFileState::new("r2-finish".into());
    r2_fin.process_line(
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": (rt0 - Duration::seconds(1)).to_rfc3339(), "content": "fin"}).to_string().as_bytes(),
        rt0,
        now,
        true,
    );
    r2_fin.process_line(
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "RUNNING", "created_at": rt0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 0, "tool_calls": [{"name": "finish"}]}).to_string().as_bytes(),
        rt0,
        now,
        true,
    );
    r2_fin.process_line(
        json!({"step_index": 2, "type": "GENERIC", "status": "DONE", "created_at": rt_tool.to_rfc3339()}).to_string().as_bytes(),
        rt_tool,
        now,
        true,
    );
    assert_eq!(r2_fin.phase, "completed");
    r2_fin.process_line(
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": rt0.to_rfc3339(), "model": "gemini-4-neon-xhigh", "output_tokens": 200, "tool_calls": [{"name": "finish"}]}).to_string().as_bytes(),
        rt_tool + Duration::seconds(1),
        now,
        true,
    );
    assert_eq!(r2_fin.phase, "completed", "finish RUNNING->DONE replay must stay completed");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn claude_late_usage_only_replay_never_resurrects_system_ended_turn() {
    let now = Utc::now();

    // Case 1: assistant with stop_reason="tool_use" ended by system:turn_duration, followed by late usage replay
    let mut st = ClaudeFileState::new("c-late-tool".into());
    st.process_line(
        json!({"timestamp": now - Duration::seconds(20), "type": "user", "message": {"content": "run"}})
            .to_string()
            .as_bytes(),
        now,
    );
    st.process_line(
        json!({"timestamp": now - Duration::seconds(14), "type": "assistant", "message": {"id": "m_tool", "model": "claude-opus", "stop_reason": "tool_use", "usage": {"output_tokens": 120}}})
            .to_string()
            .as_bytes(),
        now,
    );
    st.process_line(
        json!({"timestamp": now - Duration::seconds(10), "type": "system", "subtype": "turn_duration", "durationMs": 10000})
            .to_string()
            .as_bytes(),
        now,
    );
    assert!(st.is_completed());
    assert!(st.to_live_session(now).is_none());

    // Late usage-only replay for m_tool must update output tokens WITHOUT clearing turn_ended_by_system!
    st.process_line(
        json!({"timestamp": now - Duration::seconds(2), "type": "assistant", "message": {"id": "m_tool", "usage": {"output_tokens": 200}}})
            .to_string()
            .as_bytes(),
        now,
    );
    assert!(st.is_completed(), "late replay of completed tool_use message must not resurrect turn");
    assert!(st.to_live_session(now).is_none());
    assert_eq!(st.to_turn(now).unwrap().output_tokens, 200);

    // Case 2: assistant with stop_reason=null ended by system:api_error, followed by late usage replay of same id
    let mut st_err = ClaudeFileState::new("c-late-err".into());
    st_err.process_line(
        json!({"timestamp": now - Duration::seconds(15), "type": "user", "message": {"content": "hi"}})
            .to_string()
            .as_bytes(),
        now,
    );
    st_err.process_line(
        json!({"timestamp": now - Duration::seconds(12), "type": "assistant", "message": {"id": "m_err", "model": "claude-opus", "stop_reason": null, "usage": {"output_tokens": 40}}})
            .to_string()
            .as_bytes(),
        now,
    );
    st_err.process_line(
        json!({"timestamp": now - Duration::seconds(10), "type": "system", "subtype": "api_error"})
            .to_string()
            .as_bytes(),
        now,
    );
    assert!(st_err.is_completed());
    st_err.process_line(
        json!({"timestamp": now - Duration::seconds(3), "type": "assistant", "message": {"id": "m_err", "usage": {"output_tokens": 55}}})
            .to_string()
            .as_bytes(),
        now,
    );
    assert!(st_err.is_completed(), "late usage replay after api_error must not resurrect turn");
    assert!(st_err.to_live_session(now).is_none());
}

#[test]
fn codex_delayed_token_count_preserves_call_start_and_late_output_does_not_resurrect_ended_turn() {
    let now = DateTime::parse_from_rfc3339("2026-12-26T10:01:00Z").unwrap().with_timezone(&Utc);
    let mut st = CodexFileState::new("c-delay".into(), PathBuf::from("."), "Codex".into());

    // Call 1 finishes with tool call at t=10s; tool returns at t=20s starting Call 2;
    // delayed token_count arrives at t=28s; Call 2 finishes at t=30s (true duration = 10s, NOT 2s!).
    for line in [
        r#"{"timestamp":"2026-12-26T10:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
        r#"{"timestamp":"2026-12-26T10:00:10.000Z","type":"response_item","payload":{"type":"function_call","call_id":"call_1"}}"#,
        r#"{"timestamp":"2026-12-26T10:00:10.000Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"output_tokens":200}}}"#,
        r#"{"timestamp":"2026-12-26T10:00:20.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1"}}"#,
        // Delayed token_count arrives 8 seconds AFTER Call 2 already started!
        r#"{"timestamp":"2026-12-26T10:00:28.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":500,"input_tokens":300,"output_tokens":200}}}}"#,
    ] {
        st.process_line(line.as_bytes(), now);
    }
    let expected_start =
        DateTime::parse_from_rfc3339("2026-12-26T10:00:20.000Z").unwrap().with_timezone(&Utc);
    assert_eq!(
        st.llm_call_start,
        Some(expected_start),
        "delayed token_count must not overwrite active llm_call_start"
    );
    assert_eq!(
        st.to_live_session(now).unwrap().phase_started_at,
        Some(expected_start),
        "delayed token_count must not overwrite active phase_started_at"
    );

    // Call 2 completes at t=30s -> 10s duration for 500 tok = 50 tok/s (not 250 tok/s!)
    st.process_line(
        br#"{"timestamp":"2026-12-26T10:00:30.000Z","type":"token_usage_record","payload":{"response_id":"r2","model":"gpt-6.3-astra","usage":{"output_tokens":500}}}"#,
        now,
    );
    assert!((st.samples.last().unwrap().duration_secs() - 10.0).abs() < 0.05);

    // Turn ends via task_complete (or turn_aborted); late function_call_output & token_count must NOT resurrect it!
    st.process_line(
        br#"{"timestamp":"2026-12-26T10:00:31.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}"#,
        now,
    );
    assert!(st.to_live_session(now).is_none());
    st.process_line(
        br#"{"timestamp":"2026-12-26T10:00:35.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"late_untracked"}}"#,
        now,
    );
    assert!(
        st.to_live_session(now).is_none(),
        "late function_call_output after task_complete must not resurrect finished turn"
    );
    st.process_line(
        br#"{"timestamp":"2026-12-26T10:00:36.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":1000,"input_tokens":300,"output_tokens":700}}}}"#,
        now,
    );
    assert!(
        st.to_live_session(now).is_none(),
        "late token_count after task_complete must not resurrect finished turn"
    );
}

#[test]
fn equal_length_mtime_catchup_preserves_state_while_content_rewrite_resets() {
    let tmp = std::env::temp_dir().join(format!("zgs-mtime-fp-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&tmp).unwrap();
    let now = Utc::now();
    let t_start = (now - Duration::seconds(15)).to_rfc3339();
    let t_end = (now - Duration::seconds(5)).to_rfc3339();
    let mtime_old = std::time::SystemTime::from(now - Duration::seconds(5));
    let mtime_new = std::time::SystemTime::from(now - Duration::seconds(1));

    // 1) Codex
    let codex_path = tmp.join("codex.jsonl");
    let codex_body = format!(
        "{}\n{}\n",
        json!({"timestamp": t_start, "type": "event_msg", "payload": {"type": "task_started", "turn_id": "t1"}}),
        json!({"timestamp": t_end, "type": "token_usage_record", "payload": {"response_id": "r1", "model": "gpt-6.3-astra", "usage": {"output_tokens": 200}}}),
    );
    fs::write(&codex_path, &codex_body).unwrap();
    fs::OpenOptions::new().write(true).open(&codex_path).unwrap().set_modified(mtime_old).unwrap();

    let mut codex = CodexFileState::new("c-fp".into(), tmp.clone(), "Codex".into());
    assert!(codex.poll_file(&codex_path, now) > 0);
    assert_eq!(codex.samples.len(), 1);
    let orig_sample = codex.samples[0].clone();

    // Bump LastWriteTime without changing bytes -> must preserve samples and return 0 scanned bytes!
    fs::OpenOptions::new().write(true).open(&codex_path).unwrap().set_modified(mtime_new).unwrap();
    assert_eq!(codex.poll_file(&codex_path, now), 0);
    assert_eq!(codex.samples.len(), 1);
    assert_eq!(codex.samples[0].output_tokens, orig_sample.output_tokens);

    // Equal-length content replacement (change 200 -> 450, exact same byte length) + mtime bump -> MUST reset!
    // Match the JSON key so subsecond timestamps containing "200" cannot steal the replacement.
    let codex_body_replaced = codex_body.replacen("\"output_tokens\":200", "\"output_tokens\":450", 1);
    assert_ne!(codex_body_replaced, codex_body);
    assert_eq!(codex_body_replaced.len(), codex_body.len());
    fs::write(&codex_path, &codex_body_replaced).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&codex_path)
        .unwrap()
        .set_modified(std::time::SystemTime::from(now))
        .unwrap();
    assert!(codex.poll_file(&codex_path, now) > 0);
    assert_eq!(codex.samples[0].output_tokens, 450);

    // 2) Claude
    let claude_path = tmp.join("claude.jsonl");
    let claude_body = format!(
        "{}\n{}\n",
        json!({"timestamp": t_start, "type": "user", "message": {"content": "hello"}}),
        json!({"timestamp": t_end, "type": "assistant", "message": {"id": "m1", "model": "claude-opus", "stop_reason": "end_turn", "usage": {"output_tokens": 300}}}),
    );
    fs::write(&claude_path, &claude_body).unwrap();
    fs::OpenOptions::new().write(true).open(&claude_path).unwrap().set_modified(mtime_old).unwrap();

    let mut claude = ClaudeFileState::new("cl-fp".into());
    assert!(claude.poll_file(&claude_path, now) > 0);
    assert_eq!(claude.samples.len(), 1);
    fs::OpenOptions::new().write(true).open(&claude_path).unwrap().set_modified(mtime_new).unwrap();
    assert_eq!(claude.poll_file(&claude_path, now), 0);
    assert_eq!(claude.samples.len(), 1);

    // 3) AGY: equal-length mtime bump preserves samples & resolved end without re-running cold replay!
    let agy_path = tmp.join("transcript.jsonl");
    let agy_body = format!(
        "{}\n{}\n",
        json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": t_start, "content": "hi"}),
        json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": t_start, "model": "gemini-4-neon", "output_tokens": 400, "tool_calls": []}),
    );
    fs::write(&agy_path, &agy_body).unwrap();
    fs::OpenOptions::new().write(true).open(&agy_path).unwrap().set_modified(mtime_old).unwrap();

    let mut agy = AgyFileState::new("agy-fp".into());
    assert!(agy.poll_file(&agy_path, now) > 0);
    assert_eq!(agy.samples.len(), 1);
    let agy_end_before = agy.samples[0].end;
    // NTFS catch-up advances mtime without changing bytes -> must NOT reset or shift resolved end!
    fs::OpenOptions::new().write(true).open(&agy_path).unwrap().set_modified(mtime_new).unwrap();
    assert_eq!(agy.poll_file(&agy_path, now), 0);
    assert_eq!(agy.samples.len(), 1);
    assert_eq!(agy.samples[0].end, agy_end_before);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn agy_donor_learning_retries_after_transient_sqlite_busy() {
    use crate::agy_db::test_helpers::{create_agy_test_db, open_exclusive_lock_db, step_meta_with_enum};

    let tmp = std::env::temp_dir().join(format!("zgs-agy-busy-retry-{}", uuid::Uuid::new_v4().simple()));
    let paths = isolated_paths(&tmp);
    let convs_dir = paths.agy_dir.join("conversations");
    fs::create_dir_all(&convs_dir).unwrap();

    let now = Utc::now();
    let ts_donor = (now - Duration::seconds(40)).to_rfc3339();
    let ts_fresh = (now - Duration::seconds(3)).to_rfc3339();

    let donor_dir = paths.agy_dir.join("brain").join("donor-busy").join(".system_generated").join("logs");
    fs::create_dir_all(&donor_dir).unwrap();
    fs::write(
        donor_dir.join("transcript.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_donor}),
            json!({"step_index": 1, "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": ts_donor, "model": "gemini-4-neon-xhigh", "output_tokens": 50, "tool_calls": []}),
        ),
    )
    .unwrap();
    let neon_meta = step_meta_with_enum(1535);
    let donor_db = convs_dir.join("donor-busy.db");
    assert!(create_agy_test_db(&donor_db, false, &[(1, 15, &neon_meta)], None));

    let fresh_dir = paths.agy_dir.join("brain").join("fresh-busy").join(".system_generated").join("logs");
    fs::create_dir_all(&fresh_dir).unwrap();
    fs::write(
        fresh_dir.join("transcript.jsonl"),
        format!("{}\n", json!({"step_index": 0, "type": "USER_INPUT", "status": "DONE", "created_at": ts_fresh})),
    )
    .unwrap();
    assert!(create_agy_test_db(&convs_dir.join("fresh-busy.db"), false, &[(1, 15, &neon_meta)], None));

    // Lock the donor DB exclusively so tick 1 encounters SQLITE_BUSY (`None`).
    let lock = open_exclusive_lock_db(&donor_db).expect("lock donor db");
    let mut scanner = UnifiedConversationScanner::new();
    let snap1 = scanner.refresh(&paths, now);
    assert!(snap1.live_rate.active_models[0].pending, "enum should remain unresolved while donor is busy");
    assert!(
        !scanner.agy_db_learned_counts.contains_key("donor-busy"),
        "busy donor must NOT be permanently marked learned"
    );
    drop(lock);

    // Tick 2 after lock release MUST retry the donor and resolve Neon!
    let snap2 = scanner.refresh(&paths, now + Duration::seconds(2));
    assert_eq!(snap2.live_rate.active_models[0].label, "Neon");
    assert!(!snap2.live_rate.active_models[0].pending);
    assert_eq!(scanner.agy_db_learned_counts.get("donor-busy"), Some(&1));

    let _ = fs::remove_dir_all(&tmp);
}
