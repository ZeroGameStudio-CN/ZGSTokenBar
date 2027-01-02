use super::*;

#[test]
fn codex_official_pricing_supports_long_context_cache_write_tiers_and_unpriced_spark() {
    // gpt-6.3-astra standard: $10 in / $1 cached / $12.50 cw / $50 out
    let std_cost = estimate_usage_usd(
        Some("gpt-6.3-astra"),
        "standard",
        false,
        2_000_000,
        1_000_000,
        200_000,
        100_000,
        None,
    )
    .unwrap();
    // uncached=800k ($8) + cached=1M ($1) + cw=200k ($2.50) + out=100k ($5) = $16.50
    assert!((std_cost - 16.50).abs() < 1e-6, "got {std_cost}");

    // gpt-6.3-astra long-context (>272K): 2x input/cached/cw, 1.5x output
    let lc_cost = estimate_usage_usd(
        Some("gpt-6.3-astra"),
        "standard",
        true,
        2_000_000,
        1_000_000,
        200_000,
        100_000,
        None,
    )
    .unwrap();
    // uncached=800k ($16) + cached=1M ($2) + cw=200k ($5) + out=100k ($7.50) = $30.50
    assert!((lc_cost - 30.50).abs() < 1e-6, "got {lc_cost}");

    // ultrafast tier = 6x
    let ultra_cost = estimate_usage_usd(
        Some("gpt-6.2-sol"),
        "ultrafast",
        false,
        1_000_000,
        0,
        0,
        0,
        None,
    )
    .unwrap();
    assert!((ultra_cost - 12.0).abs() < 1e-6, "got {ultra_cost}");

    // spark is explicitly unpriced
    assert!(estimate_usage_usd(
        Some("gpt-5.3-codex-spark"),
        "standard",
        false,
        1_000_000,
        0,
        0,
        100_000,
        None
    )
    .is_none());

    // Grok direct_usd (costUsdTicks / 1e10) takes precedence over fallback model catalog
    let grok = estimate_usage_usd(
        Some("grok-4.7-build"),
        "standard",
        false,
        22_341,
        1_664,
        0,
        32_028,
        Some(0.234354),
    )
    .unwrap();
    assert!((grok - 0.234354).abs() < 1e-9);
}

#[test]
fn build_summary_aggregates_per_agent_and_all_agent_grand_totals() {
    let today_str = Local::now().date_naive().format("%Y-%m-%d").to_string();
    let codex = CodexSummaryIndex {
        schema_version: CODEX_INDEX_SCHEMA,
        historical_baseline_tokens: None,
        files: {
            let mut files = CodexRollup::default();
            files.record(CodexSummaryFile {
                has_token_data: true,
                total_tokens: 1_100_000,
                latest_local_date: Some(today_str.clone()),
                latest_day_tokens: 1_100_000,
                input_tokens: Some(1_000_000),
                cached_input_tokens: Some(500_000),
                accounting_version: CODEX_ACCOUNTING_VERSION,
                legacy_lifetime_only: None,
                baseline_tokens: None,
                daily_model_usage: Some(vec![CodexDailyModelUsage {
                    local_date: today_str.clone(),
                    model: Some("gpt-6.3-astra".into()),
                    pricing_tier: "standard".into(),
                    is_long_context: false,
                    input_tokens: 1_000_000,
                    cached_input_tokens: 500_000,
                    output_tokens: 100_000,
                    unattributed_tokens: 0,
                    cache_write_input_tokens: 0,
                }]),
            }, Local::now().date_naive());
            files
        },
    };
    let mut ext = ExternalProviderLedgerState::default();
    ext.files.insert(
        "agy-1".into(),
        ExternalFileEntry {
            provider: PROVIDER_AGY.into(),
            length: 100,
            last_write_utc_ticks: 1,
            by_day: [(today_str.clone(), 1_100_000)].into_iter().collect(),
            by_day_cache: Some(
                [(
                    today_str.clone(),
                    ExternalDayCache {
                        input: 1_000_000,
                        cached_read: 500_000,
                        cache_write: 0,
                    },
                )]
                .into_iter()
                .collect(),
            ),
            by_day_model: Some(vec![ExternalDailyModelUsage {
                local_date: today_str.clone(),
                model: Some("gemini-4-neon-xhigh".into()),
                is_long_context: false,
                input_tokens: 1_000_000,
                cached_input_tokens: 500_000,
                cache_write_input_tokens: 0,
                output_tokens: 100_000,
                direct_usd: None,
            }]),
        },
    );
    ext.files.insert(
        "claude-1".into(),
        ExternalFileEntry {
            provider: PROVIDER_CLAUDE.into(),
            length: 100,
            last_write_utc_ticks: 1,
            by_day: [(today_str.clone(), 500_000)].into_iter().collect(),
            by_day_cache: None,
            by_day_model: Some(vec![ExternalDailyModelUsage {
                local_date: today_str.clone(),
                model: Some("claude-fable-5".into()),
                is_long_context: false,
                input_tokens: 400_000,
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                output_tokens: 100_000,
                direct_usd: None,
            }]),
        },
    );

    let sum = build_summary_from(Some(codex), Some(&ext));
    let grand = sum.period_totals.get("today").unwrap();
    let rows = sum.periods.get("today").unwrap();
    assert_eq!(grand.tokens, 2_700_000);
    // Codex: 500k*10 + 500k*1 + 100k*50 = $10.50; AGY: 500k*2 + 500k*0.2 + 100k*12 = $2.30; Total = $12.80
    let codex_row = rows.iter().find(|r| r.provider_id == PROVIDER_CODEX).unwrap();
    let agy_row = rows.iter().find(|r| r.provider_id == PROVIDER_AGY).unwrap();
    let claude_row = rows.iter().find(|r| r.provider_id == PROVIDER_CLAUDE).unwrap();
    assert!((codex_row.usd_estimate.unwrap() - 10.50).abs() < 1e-6);
    assert!(!codex_row.cost_partial);
    assert!((agy_row.usd_estimate.unwrap() - 2.30).abs() < 1e-6);
    assert!(claude_row.usd_estimate.is_none());
    assert!(claude_row.cost_partial);
    assert!((grand.usd_estimate.unwrap() - 12.80).abs() < 1e-6);
    assert!(grand.cost_partial, "unpriced claude-fable-5 should mark all-agent total partial");
    assert!((sum.today_usd_estimate.unwrap() - 12.80).abs() < 1e-6);
    assert!(sum.today_cost_partial);
}

#[test]
fn claude_subagents_and_partial_utf8_trailing_lines_are_counted_cleanly() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-fix-{}", uuid::Uuid::new_v4()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("bridge").join("instances.json");

    let sub = paths
        .claude_dir
        .join("projects")
        .join("proj")
        .join("sess-1")
        .join("subagents")
        .join("agent-a.jsonl");
    fs::create_dir_all(sub.parent().unwrap()).unwrap();
    let now = Utc::now();
    let valid_line = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "assistant",
        "message": {
            "id": "msg_sub_1",
            "model": "claude-sonnet-4",
            "usage": { "input_tokens": 1000, "output_tokens": 250 }
        }
    })
    .to_string();
    // Append a trailing line cut mid-UTF-8 (first 2 bytes of a 3-byte Chinese char)
    let mut bytes = format!("{valid_line}\n{{\"text\":\"").into_bytes();
    bytes.extend_from_slice(&"中文".as_bytes()[..2]);
    fs::write(&sub, &bytes).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let sum = ledger.refresh(now);
    assert_eq!(sum.all_time_total, 1250);

    // Complete the trailing UTF-8 line and append a second message
    let valid_line2 = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "assistant",
        "message": {
            "id": "msg_sub_2",
            "model": "claude-sonnet-4",
            "usage": { "input_tokens": 500, "output_tokens": 100 }
        }
    })
    .to_string();
    let bytes2 = format!("{valid_line}\n{{\"text\":\"中文\"}}\n{valid_line2}\n").into_bytes();
    fs::write(&sub, &bytes2).unwrap();
    let sum2 = ledger.refresh(now + Duration::seconds(2));
    assert_eq!(sum2.all_time_total, 1850);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn historical_baseline_without_timestamp_counts_new_codex_files() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-base-{}", uuid::Uuid::new_v4()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("bridge").join("instances.json");
    fs::create_dir_all(&paths.data_dir).unwrap();
    fs::write(
        paths.codex_ledger_path(),
        serde_json::json!({
            "schemaVersion": CODEX_INDEX_SCHEMA,
            "historicalBaselineTokens": 10000,
            "files": []
        })
        .to_string(),
    )
    .unwrap();
    let sess = paths.codex_home.join("sessions").join("rollout-new.jsonl");
    fs::create_dir_all(sess.parent().unwrap()).unwrap();
    let now = Utc::now();
    let line = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": { "total_token_usage": { "total_tokens": 2500, "input_tokens": 2000, "output_tokens": 500 } }
        }
    })
    .to_string();
    fs::write(&sess, format!("{line}\n")).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let sum = ledger.refresh(now);
    assert_eq!(sum.codex_total, 12500);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ledger_parsers_skip_overlong_lines_preserving_offsets_and_totals() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-overlong-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    let huge = "X".repeat(MAX_LEDGER_LINE_BYTES + 4096);

    // 1) Codex rollout with >4 MiB tool-output line between two token_count events
    let codex_file = paths.codex_home.join("sessions").join("rollout-overlong.jsonl");
    fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
    let tc1 = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "event_msg",
        "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 1000, "input_tokens": 800, "output_tokens": 200 } } }
    });
    let tc2 = serde_json::json!({
        "timestamp": now.to_rfc3339(),
        "type": "event_msg",
        "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": 1700, "input_tokens": 1400, "output_tokens": 300 } } }
    });
    fs::write(&codex_file, format!("{tc1}\n{{\"output\":\"{huge}\"}}\n{tc2}\n")).unwrap();

    // 2) Fork meta > 256 KiB returns None safely without unbounded read
    let big_meta = root.join("big-meta.jsonl");
    fs::write(&big_meta, format!("{{\"type\":\"session_meta\",\"pad\":\"{}\"}}\n", "M".repeat(300 * 1024))).unwrap();
    assert!(read_codex_fork_meta(&big_meta).is_none());

    // 3) Parent baseline skips > 512 KiB line and still finds token_count after it
    let big_parent = root.join("big-parent.jsonl");
    fs::write(&big_parent, format!("{{\"pad\":\"{}\"}}\n{tc1}\n", "P".repeat(600 * 1024))).unwrap();
    assert_eq!(read_parent_baseline_at(&big_parent, now + Duration::seconds(1)), Some((1000, 800, 0, 0)));

    // 4) AGY transcript with > 4 MiB line between two steps
    let agy_file = paths
        .agy_dir
        .join("brain")
        .join("ov-1")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(agy_file.parent().unwrap()).unwrap();
    let agy1 = serde_json::json!({"created_at": now.to_rfc3339(), "type": "PLANNER_RESPONSE", "step_index": 1, "input_tokens": 400, "output_tokens": 100});
    fs::write(&agy_file, format!("{{\"blob\":\"{huge}\"}}\n{agy1}\n")).unwrap();

    // 5) Grok updates.jsonl with > 4 MiB line before valid usage update
    let grok_file = paths.grok_dir.join("sessions").join("g-ov").join("updates.jsonl");
    fs::create_dir_all(grok_file.parent().unwrap()).unwrap();
    let g1 = serde_json::json!({"timestamp": now.to_rfc3339(), "params": {"update": {"responseId": "gr1", "usage": {"inputTokens": 200, "outputTokens": 100, "totalTokens": 300}}}});
    fs::write(&grok_file, format!("{{\"blob\":\"{huge}\"}}\n{g1}\n")).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let sum = ledger.refresh(now);
    assert_eq!(sum.codex_total, 1700);
    assert_eq!(sum.all_time_total, 1700 + 500 + 300);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ledger_coalesces_active_disk_flushes_keeps_live_summary_and_flushes_on_drop() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-throttle-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    let codex_file = paths.codex_home.join("sessions").join("rollout-throttle.jsonl");
    fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
    let mk_tc = |n: i64| {
        serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 100, "output_tokens": 100 } } }
        })
        .to_string()
    };

    {
        let mut ledger = UnifiedTokenLedger::new(paths.clone());
        // Tick 1 (cold): flushes immediately to disk
        let line1 = format!("{}\n", mk_tc(1000));
        fs::write(&codex_file, &line1).unwrap();
        let s1 = ledger.refresh(now);
        assert_eq!(s1.codex_total, 1000);
        let disk_after_1 = fs::read(paths.codex_ledger_path()).unwrap();

        // Tick 2 (+30s, inside 5m throttle): live summary updates immediately WITHOUT rewriting disk JSON!
        let line2 = format!("{line1}{}\n", mk_tc(1800));
        fs::write(&codex_file, &line2).unwrap();
        let s2 = ledger.refresh(now + Duration::seconds(30));
        assert_eq!(s2.codex_total, 1800);
        let disk_after_2 = fs::read(paths.codex_ledger_path()).unwrap();
        assert_eq!(disk_after_1, disk_after_2, "active update within 5m must coalesce disk writes");
        // Drop triggers automatic flush of pending 1800 total!
    }

    // Fresh cold ledger must observe persisted 1800 from Drop flush!
    let reloaded = UnifiedTokenLedger::new(paths.clone());
    assert_eq!(reloaded.summary().codex_total, 1800);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ledger_midnight_rollover_preserves_and_flushes_dirty_tokens_even_when_file_sig_unchanged() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-midnight-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    let codex_file = paths.codex_home.join("sessions").join("rollout-midnight.jsonl");
    fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
    let mk_tc = |n: i64| {
        serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 100, "output_tokens": 100 } } }
        })
        .to_string()
    };

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let line1 = format!("{}\n", mk_tc(1000));
    fs::write(&codex_file, &line1).unwrap();
    assert_eq!(ledger.refresh(now).codex_total, 1000);

    // Second write within 30s -> buffered in memory (`dirty_keys` non-empty, disk still 1000)
    let line2 = format!("{line1}{}\n", mk_tc(2200));
    fs::write(&codex_file, &line2).unwrap();
    assert_eq!(ledger.refresh(now + Duration::seconds(10)).codex_total, 2200);

    // Simulate midnight rollover with NO new file change and <60s since last_dirty_at:
    // overlay + summary_day reflect yesterday while Local::now() is today.
    let yesterday = Local::now().date_naive() - Duration::days(1);
    ledger.last_summary_day = Some(yesterday);
    if let Some(ov) = ledger.codex_overlay.as_mut() {
        ov.summary_day = yesterday;
    }
    // Hold a transient lock first to verify current_codex_summary never drops dirty tokens on failed flush
    {
        let _busy = FileLock::acquire(&paths.codex_ledger_path(), std::time::Duration::from_secs(1)).unwrap();
        let during_lock = ledger.current_codex_summary(Local::now().date_naive());
        let LedgerRead::Ok(idx) = during_lock else {
            panic!("dirty overlay must stay readable during transient lock");
        };
        assert_eq!(idx.files.all, 2200);
    }
    // Now refresh with unchanged file signature -> must flush dirty 2200 to disk AND preserve 2200 in summary!
    let after_midnight = ledger.refresh(now + Duration::seconds(20));
    assert_eq!(after_midnight.codex_total, 2200);
    assert!(
        ledger.codex_overlay.as_ref().is_some_and(|ov| ov.dirty_keys.is_empty()),
        "midnight rollover must flush dirty Codex overlay"
    );
    let cold = UnifiedTokenLedger::new(paths.clone());
    assert_eq!(cold.summary().codex_total, 2200);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unchanged_no_token_cold_codex_file_does_not_bypass_coalescing_and_rescans_on_append() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-notok-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    let sessions = paths.codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();

    let mk_tc = |n: i64| {
        serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 50, "output_tokens": 50 } } }
        })
        .to_string()
    };

    // 1) A no-token Codex rollout (`has_token_data == false`) plus an active rollout.
    let empty_rollout = sessions.join("rollout-2026-12-25T00-00-00-notok.jsonl");
    let empty_line = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n";
    fs::write(&empty_rollout, empty_line).unwrap();
    let active_rollout = sessions.join("rollout-2026-12-29T00-00-00-active.jsonl");
    let active_1 = format!("{}\n", mk_tc(1000));
    fs::write(&active_rollout, &active_1).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    assert_eq!(ledger.refresh(now).codex_total, 1000);

    // Move the no-token entry into `cold_meta` (simulating >32 newer active sessions).
    let empty_key = sha256_hex(b"rollout-2026-12-25T00-00-00-notok.jsonl");
    if let Some(ov) = ledger.codex_overlay.as_mut()
        && let Some(row) = ov.hot_files.remove(&empty_key)
    {
        assert!(!row.has_token_data);
        ov.cold_meta.insert(
            empty_key.clone(),
            CodexColdMeta {
                length: row.length,
                ticks: row.last_write_time_utc_ticks,
                schema_current: true,
                has_token_data: false,
            },
        );
    }

    // 2) Active session grows within 5m: unchanged cold `has_token_data == false` file MUST NOT
    //    bust `can_fast_update` or trigger a disk rewrite!
    let disk_before = fs::read(paths.codex_ledger_path()).unwrap();
    let active_2 = format!("{active_1}{}\n", mk_tc(1750));
    fs::write(&active_rollout, &active_2).unwrap();
    assert_eq!(ledger.refresh(now + Duration::seconds(30)).codex_total, 1750);
    let disk_after = fs::read(paths.codex_ledger_path()).unwrap();
    assert_eq!(
        disk_before, disk_after,
        "unchanged cold has_token_data=false file must not bypass 5m disk write coalescing"
    );

    // 3) When the cold no-token file later appends a real token_count event, it MUST wake up,
    //    rescan from byte 0, and count its tokens accurately.
    let populated = format!("{empty_line}{}\n", mk_tc(600));
    fs::write(&empty_rollout, &populated).unwrap();
    assert_eq!(ledger.refresh(now + Duration::seconds(60)).codex_total, 2350);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn external_ledger_coalesces_with_cold_grok_shadowed_and_empty_entries() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-ext-grok-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    // 1) Grok dir with BOTH authoritative usage.json and shadowed updates.jsonl
    let grok_both_dir = paths.grok_dir.join("sessions").join("both");
    fs::create_dir_all(&grok_both_dir).unwrap();
    let usage_p = grok_both_dir.join("usage.json");
    let updates_shadowed_p = grok_both_dir.join("updates.jsonl");
    fs::write(
        &usage_p,
        serde_json::json!({
            "totalTokens": 500,
            "promptTokens": 400,
            "completionTokens": 100
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        &updates_shadowed_p,
        format!(
            "{}\n",
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "params": {"update": {"responseId": "r1", "usage": {"inputTokens": 400, "outputTokens": 100, "totalTokens": 500}}}
            })
        ),
    )
    .unwrap();

    // 2) Grok dir with an empty updates.jsonl (pre-existing empty ledger entry with has_by_day=false)
    let grok_empty_dir = paths.grok_dir.join("sessions").join("empty");
    fs::create_dir_all(&grok_empty_dir).unwrap();
    let empty_updates_p = grok_empty_dir.join("updates.jsonl");
    fs::write(&empty_updates_p, "{\"event\":\"noop\"}\n").unwrap();
    let empty_meta = fs::metadata(&empty_updates_p).unwrap();
    let empty_ticks = system_time_to_dotnet_ticks(empty_meta.modified().unwrap());

    // 3) Active AGY transcript
    let agy_p = paths
        .agy_dir
        .join("brain")
        .join("conv-1")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    fs::create_dir_all(agy_p.parent().unwrap()).unwrap();
    let agy1 = serde_json::json!({
        "created_at": now.to_rfc3339(),
        "type": "PLANNER_RESPONSE",
        "step_index": 1,
        "input_tokens": 200,
        "output_tokens": 50
    })
    .to_string();
    fs::write(&agy_p, format!("{agy1}\n")).unwrap();

    // Seed external ledger with the empty updates.jsonl entry (mimicking legacy empty rows)
    fs::create_dir_all(paths.external_ledger_path().parent().unwrap()).unwrap();
    let mut seed = ExternalProviderLedgerState::default();
    seed.files.insert(
        empty_updates_p.to_string_lossy().to_string(),
        ExternalFileEntry {
            provider: PROVIDER_GROK.into(),
            length: empty_meta.len() as i64,
            last_write_utc_ticks: empty_ticks,
            by_day: BTreeMap::new(),
            by_day_cache: None,
            by_day_model: Some(Vec::new()),
        },
    );
    write_ledger(&paths.external_ledger_path(), &seed).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let s1 = ledger.refresh(now);
    assert_eq!(s1.all_time_total, 500 + 250);

    // Move both Grok entries into `cold_meta` (simulating >HOT_LEDGER_SEED_LIMIT newer files).
    let usage_key = usage_p.to_string_lossy().to_string();
    let empty_key = empty_updates_p.to_string_lossy().to_string();
    if let Some(ov) = ledger.ext_overlay.as_mut() {
        for k in [&usage_key, &empty_key] {
            if let Some(entry) = ov.hot_files.remove(k) {
                ov.cold_meta.insert(
                    k.clone(),
                    ExtColdMeta {
                        length: entry.length,
                        ticks: entry.last_write_utc_ticks,
                        has_by_day: !entry.by_day.is_empty(),
                        has_by_day_model: entry.by_day_model.is_some(),
                    },
                );
                ov.cold_rollup.record_entry(&entry);
            }
        }
    }

    // Tick 2 (+30s): AGY grows -> must update live summary WITHOUT rewriting external ledger JSON!
    let disk_before = fs::read(paths.external_ledger_path()).unwrap();
    let agy2 = serde_json::json!({
        "created_at": now.to_rfc3339(),
        "type": "PLANNER_RESPONSE",
        "step_index": 2,
        "input_tokens": 300,
        "output_tokens": 100
    })
    .to_string();
    fs::write(&agy_p, format!("{agy1}\n{agy2}\n")).unwrap();
    let s2 = ledger.refresh(now + Duration::seconds(30));
    assert_eq!(s2.all_time_total, 500 + 250 + 400);
    let disk_after = fs::read(paths.external_ledger_path()).unwrap();
    assert_eq!(
        disk_before, disk_after,
        "cold shadowed Grok updates.jsonl and unchanged empty Grok rows must not bust 5m coalescing"
    );

    // Tick 3 (+60s): when the cold empty Grok updates.jsonl later gets real tokens, it wakes up!
    fs::write(
        &empty_updates_p,
        format!(
            "{{\"event\":\"noop\"}}\n{}\n",
            serde_json::json!({
                "timestamp": now.to_rfc3339(),
                "params": {"update": {"responseId": "g2", "usage": {"inputTokens": 70, "outputTokens": 30, "totalTokens": 100}}}
            })
        ),
    )
    .unwrap();
    let s3 = ledger.refresh(now + Duration::seconds(60));
    assert_eq!(s3.all_time_total, 500 + 250 + 400 + 100);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn frozen_mtime_active_codex_file_stays_pinned_hot_after_promotion() {
    let root = std::env::temp_dir().join(format!("zgs-ledger-frozen-mt-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.cockpit_dir = root.join("cockpit");
    paths.codex_home = root.join("codex");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = root.join("missing.json");

    let now = Utc::now();
    let sessions = paths.codex_home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let mk_tc = |n: i64| {
        serde_json::json!({
            "timestamp": now.to_rfc3339(),
            "type": "event_msg",
            "payload": { "type": "token_count", "info": { "total_token_usage": { "total_tokens": n, "input_tokens": n - 50, "output_tokens": 50 } } }
        })
        .to_string()
    };

    // Create HOT_LEDGER_SEED_LIMIT + 8 idle files with current mtime, plus 1 older active file
    // whose mtime stays frozen in the past (simulating NTFS open-handle mtime freeze).
    let frozen_path = sessions.join("rollout-frozen-old.jsonl");
    let frozen_1 = format!("{}\n", mk_tc(1000));
    fs::write(&frozen_path, &frozen_1).unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86400);
    File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();

    for i in 0..(HOT_LEDGER_SEED_LIMIT + 8) {
        let p = sessions.join(format!("rollout-idle-{i:03}.jsonl"));
        fs::write(&p, format!("{}\n", mk_tc(100))).unwrap();
    }
    let idle_total = (HOT_LEDGER_SEED_LIMIT as i64 + 8) * 100;

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    // Initial scan: all files updated -> seed picks newest; move frozen into cold_meta
    assert_eq!(ledger.refresh(now).codex_total, idle_total + 1000);
    let frozen_key = sha256_hex(b"rollout-frozen-old.jsonl");
    if let Some(ov) = ledger.codex_overlay.as_mut()
        && let Some(row) = ov.hot_files.remove(&frozen_key)
    {
        ov.cold_meta.insert(
            frozen_key.clone(),
            CodexColdMeta {
                length: row.length,
                ticks: row.last_write_time_utc_ticks,
                schema_current: true,
                has_token_data: row.has_token_data,
            },
        );
        ov.cold_rollup.record_index(&row, Local::now().date_naive());
    }

    // Tick 2 (+30s): frozen-mtime file grows while keeping its old mtime -> wakes up once
    // and MUST be pinned into hot_files!
    let frozen_2 = format!("{frozen_1}{}\n", mk_tc(1600));
    fs::write(&frozen_path, &frozen_2).unwrap();
    File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();
    assert_eq!(ledger.refresh(now + Duration::seconds(30)).codex_total, idle_total + 1600);
    assert!(
        ledger.codex_overlay.as_ref().is_some_and(|ov| ov.hot_files.contains_key(&frozen_key)),
        "promoted frozen-mtime active file must stay pinned in hot_files"
    );

    // Tick 3 (+60s): frozen-mtime file grows again with frozen mtime -> MUST coalesce in RAM
    // with ZERO disk rewrite!
    let disk_before = fs::read(paths.codex_ledger_path()).unwrap();
    let frozen_3 = format!("{frozen_2}{}\n", mk_tc(2400));
    fs::write(&frozen_path, &frozen_3).unwrap();
    File::options().write(true).open(&frozen_path).unwrap().set_modified(old_time).unwrap();
    assert_eq!(ledger.refresh(now + Duration::seconds(60)).codex_total, idle_total + 2400);
    let disk_after = fs::read(paths.codex_ledger_path()).unwrap();
    assert_eq!(
        disk_before, disk_after,
        "subsequent writes to promoted frozen-mtime Codex file must coalesce in RAM"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn agy_usage_journal_merges_step_counters_monotonically() {
    let root = std::env::temp_dir().join(format!("zgs-agy-journal-mono-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("transcript.jsonl");
    let ts = Utc::now().to_rfc3339();
    // Initial full record followed by a partial replay omitting input_tokens/cache_read_tokens.
    let content = format!(
        "{}\n{}\n",
        serde_json::json!({
            "created_at": ts,
            "type": "PLANNER_RESPONSE",
            "step_index": 7,
            "model": "gemini-3.1-flash-lite",
            "input_tokens": 1000,
            "cache_read_tokens": 800,
            "cache_creation_tokens": 200,
            "output_tokens": 150
        }),
        serde_json::json!({
            "created_at": ts,
            "type": "PLANNER_RESPONSE",
            "step_index": 7,
            "output_tokens": 300
        }),
    );
    fs::write(&path, &content).unwrap();
    let mut journal = UsageJournal::default();
    let (by_day, by_cache, by_model) = journal.read(&path, true, content.len() as u64).unwrap();
    let total_day: i64 = by_day.values().sum();
    assert_eq!(total_day, 1000 + 800 + 200 + 300);
    let cache = by_cache.values().next().unwrap();
    assert_eq!(cache.input, 2000);
    assert_eq!(cache.cached_read, 800);
    assert_eq!(cache.cache_write, 200);
    assert_eq!(by_model.len(), 1);
    assert_eq!(by_model[0].output_tokens, 300);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gemini_3_1_flash_lite_uses_flash_lite_pricing_not_3_1_flash() {
    let lite_usd = estimate_usage_usd(
        Some("gemini-3.1-flash-lite"),
        "standard",
        false,
        1_000_000,
        0,
        0,
        1_000_000,
        None,
    )
    .expect("flash-lite pricing");
    let flash_usd = estimate_usage_usd(
        Some("gemini-3.1-flash"),
        "standard",
        false,
        1_000_000,
        0,
        0,
        1_000_000,
        None,
    )
    .expect("3.1-flash pricing");
    // flash-lite = $0.10 in + $0.40 out = $0.50; 3.1-flash = $0.50 in + $3.00 out = $3.50.
    assert!((lite_usd - 0.50).abs() < 1e-6, "got {lite_usd}");
    assert!((flash_usd - 3.50).abs() < 1e-6, "got {flash_usd}");
}
