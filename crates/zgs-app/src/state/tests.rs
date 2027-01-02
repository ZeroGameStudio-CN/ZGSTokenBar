use super::*;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use zgs_core::providers::{QuotaCard, QuotaWindow};

fn test_card(key: &str, provider: &str, used: f64, source: &str, id_hash: Option<&str>) -> QuotaCard {
    QuotaCard {
        key: key.into(),
        provider: provider.into(),
        label: key.into(),
        badge: Some("Pro".into()),
        accent: "#739df5".into(),
        active: source != "cockpit-cache",
        account_hint: None,
        selector: Some(key.into()),
        identity_hash: id_hash.map(String::from),
        source: source.into(),
        windows: vec![QuotaWindow {
            label: "7d".into(),
            used_percent: Some(used),
            resets_at: None,
            duration_seconds: 604_800,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        }],
        balance_text: None,
        credits_balance: None,
        subscription_active_until: None,
        benefits: Default::default(),
        reset_cards: None,
        account_today_tokens: None,
        account_today_date: None,
        account_today_source: None,
        account_lifetime_tokens: None,
        captured_at: None,
        attempted_at: None,
        error: None,
    }
}

#[test]
fn fresh_router_polls_replace_running_state_and_recover_after_loss() {
    let now = Utc::now();
    let sample = |n: i64| RouterOverview {
        available: true,
        instance_id: "A".into(),
        observed_at: Some(now + chrono::Duration::seconds(n)),
        queued_count: n + 1,
        verify_queued_count: n,
        state: "running".into(),
        running_count: 1,
        verify_overview: Some(json!({"active":[{"slotId":"v1"}]})),
        ..Default::default()
    };
    let mut state = RouterOverview::default();
    for n in [1, 2, 3] {
        apply_router_poll(&mut state, sample(n));
        assert!(state.available && !state.stale);
        assert_eq!(state.queued_count, n + 1);
        assert_eq!(state.observed_at, sample(n).observed_at);
    }
    let partial = || RouterOverview {
        available: true, stale: true, instance_id: "A".into(), queued_count: 2, ..Default::default()
    };
    for _ in 0..2 {
        apply_router_poll(&mut state, partial());
        assert!(state.stale);
        assert_eq!((state.queued_count, state.running_count), (5, 1));
        assert_eq!(state.observed_at, sample(3).observed_at);
    }
    apply_router_poll(&mut state, RouterOverview::default());
    assert!(!state.available && state.stale);
    apply_router_poll(&mut state, sample(6));
    assert!(state.available && !state.stale);
    assert_eq!(state.queued_count, 7);
    apply_router_poll(&mut state, RouterOverview { instance_id: "B".into(), ..partial() });
    assert!(state.verify_overview.is_none());
    assert_eq!(state.queued_count, 2);
}

#[test]
fn router_godot_only_exit_clears_state_and_contended_preserves_counts() {
    use zgs_core::router::GodotAdmissionOverview;

    let g = GodotAdmissionOverview {
        available: true,
        scope: "v1".into(),
        active_count: 1,
        active_gpu_count: 1,
        queued_count: 2,
        queued_gpu_count: 2,
        ..Default::default()
    };
    let mut state = RouterOverview::default();
    // 1) Godot-only mode while Unity is offline.
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            instance_id: "godot:v1".into(),
            observed_at: Some(Utc::now()),
            state: "running".into(),
            running_count: 1,
            queued_count: 2,
            godot_admission: Some(g.clone()),
            ..Default::default()
        },
    );
    assert!(state.available && state.running_count == 1 && state.queued_count == 2);

    // 2) Transient mutex contention keeps last-good Godot-only state (stale) without dropping it.
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: false,
            state: "unavailable".into(),
            godot_contended: true,
            ..Default::default()
        },
    );
    assert!(state.stale && state.godot_admission.is_some() && state.running_count == 1);

    // 3) Clean Godot exit (godot_contended == false) clears zombie state cleanly to unavailable.
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: false,
            state: "unavailable".into(),
            godot_contended: false,
            ..Default::default()
        },
    );
    assert!(!state.available && !state.stale && state.godot_admission.is_none());
    assert_eq!((state.running_count, state.queued_count), (0, 0));

    // 4) Unity online + Godot active: contended poll preserves Godot counts; clean Godot exit does not resurrect on partial Unity poll.
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            instance_id: "v6:1".into(),
            observed_at: Some(Utc::now()),
            state: "running".into(),
            running_count: 2,
            queued_count: 3,
            godot_admission: Some(g),
            ..Default::default()
        },
    );
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            instance_id: "v6:1".into(),
            observed_at: Some(Utc::now()),
            state: "idle".into(),
            running_count: 0,
            queued_count: 0,
            godot_contended: true,
            ..Default::default()
        },
    );
    assert_eq!((state.running_count, state.queued_count), (1, 2));
    assert_eq!(state.state, "running");

    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            stale: true,
            instance_id: "v6:1".into(),
            queued_count: 0,
            godot_contended: false,
            ..Default::default()
        },
    );
    assert!(state.godot_admission.is_none());
    assert_eq!((state.running_count, state.queued_count), (0, 0));

    // 5) godot_today updates while Unity is offline (!available) and does NOT resurrect stale yesterday totals on partial Unity poll.
    let make_today = |day: &str, runs: i64| zgs_core::router::GodotDailySummary {
        day: day.into(),
        runs,
        passed: runs,
        failed: 0,
        m5_runs: runs,
        local_runs: 0,
        occupied_seconds: 60.0,
        avg_exec_seconds: 10.0,
        median_exec_seconds: 10.0,
        avg_wait_seconds: 0.0,
        ..Default::default()
    };
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            instance_id: "v6:1".into(),
            observed_at: Some(Utc::now()),
            state: "idle".into(),
            godot_today: Some(make_today("2027-01-01", 10)),
            ..Default::default()
        },
    );
    assert_eq!(state.godot_today.as_ref().map(|d| d.runs), Some(10));

    // Unity drops offline (!available): godot_today must still update from local JSONL!
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: false,
            instance_id: "v6:1".into(),
            state: "unavailable".into(),
            godot_today: Some(make_today("2027-01-02", 14)),
            ..Default::default()
        },
    );
    assert_eq!(state.godot_today.as_ref().map(|d| (d.day.as_str(), d.runs)), Some(("2027-01-02", 14)));

    // Across midnight with partial Unity outage (stale + godot_today: None): yesterday's summary must NOT resurrect!
    apply_router_poll(
        &mut state,
        RouterOverview {
            available: true,
            stale: true,
            instance_id: "v6:1".into(),
            godot_today: None,
            ..Default::default()
        },
    );
    assert!(state.godot_today.is_none());
}

#[test]
fn collapsed_dock_shows_only_in_use_accounts_and_folds_unused_into_overflow() {
    let tmp = std::env::temp_dir().join(format!("zgs-state-test-{}", uuid::Uuid::new_v4().simple()));
    let paths = AppPaths::for_data_dir(tmp.clone());
    let mut s = SharedAppState::new(paths);
    s.settings.glass_dock_expanded = false;
    s.settings.glass_dock_max_rings = 6;
    s.quota.cards = vec![
        test_card("codex.active", "codex", 10.0, "local", Some("h_codex_1")),
        test_card("codex.idle", "codex", 65.0, "cockpit", Some("h_codex_2")),
        test_card(
            "cockpit:antigravity:a1",
            "antigravity",
            0.0,
            "cockpit-cache",
            Some("4BE83DEA76C4144C492F438E6B39D2CE3A78F70D465D809BFE3CE6EE64BE7987"),
        ),
        test_card(
            "cockpit:antigravity:a2",
            "antigravity",
            85.0,
            "cockpit-cache",
            Some("FDA1E9EF2718EFE81928F9C28C9CC9ED2144E38D33BFAA948923BEEE4D19EE60"),
        ),
        test_card("grok.local", "grok", 50.0, "api", Some("h_grok")),
    ];
    s.activity = UsageActivitySnapshot {
        home_selectors: Default::default(),
        provider_active: [
            ("codex".into(), Some(true)),
            ("antigravity".into(), Some(true)),
            ("grok".into(), Some(false)),
        ]
        .into_iter()
        .collect(),
        active_antigravity_identities: Some(["4be83dea76c4144c".into()].into_iter().collect()),
        active_codex_selectors: Some(["codex.active".into()].into_iter().collect()),
        active_codex_identities: HashSet::new(),
        active_grok_identities: HashSet::new(),
    };

    // Collapsed: ONLY codex.active (90% rem) & agy a1 (100% rem!) stay visible;
    // unused accounts with partial usage (codex.idle 35%, agy a2 15%, grok 50%) collapse into +3!
    let m = s.dock_model();
    let vis_keys: Vec<&str> = m.visible_rings.iter().map(|r| r.card_key.as_str()).collect();
    assert_eq!(vis_keys, vec!["codex.active", "cockpit:antigravity:a1"]);
    assert_eq!(m.hidden_ring_count, 3);
    assert!(m.overflow_urgent, "agy a2 has 15% remaining so +3 chip should flag urgent");
    assert!(!m.show_collapse_overflow);

    // When ZERO accounts are in use, collapsed dock shows 0 rings and +5 (never forces an unused ring!)
    s.activity.provider_active.insert("codex".into(), Some(false));
    s.activity.provider_active.insert("antigravity".into(), Some(false));
    let m_none = s.dock_model();
    assert!(m_none.visible_rings.is_empty());
    assert_eq!(m_none.hidden_ring_count, 5);

    // Expanded: shows all 5 accounts inline and exposes `<` collapse chip!
    s.settings.glass_dock_expanded = true;
    let m_exp = s.dock_model();
    assert_eq!(m_exp.visible_rings.len(), 5);
    assert_eq!(m_exp.hidden_ring_count, 0);
    assert!(m_exp.show_collapse_overflow);

    // Multi-account index badges: Codex (2 eligible) -> Some(1), Some(2); AGY (2 eligible) -> Some(1), Some(2); Grok (1 eligible) -> None!
    let codex_indices: Vec<Option<usize>> = m_exp
        .visible_rings
        .iter()
        .filter(|r| r.provider == "codex")
        .map(|r| r.account_index)
        .collect();
    assert_eq!(codex_indices, vec![Some(1), Some(2)]);
    let grok_idx = m_exp
        .visible_rings
        .iter()
        .find(|r| r.provider == "grok")
        .unwrap()
        .account_index;
    assert_eq!(grok_idx, None);

    // Adaptive ring cap clamps collapsed taskbar rings while preserving overflow count
    s.settings.glass_dock_expanded = false;
    s.settings.taskbar_docked = true;
    s.activity.provider_active.insert("codex".into(), Some(true));
    s.activity.provider_active.insert("antigravity".into(), Some(true));
    s.adaptive_ring_cap = Some(1);
    let m_capped = s.dock_model();
    assert_eq!(m_capped.visible_rings.len(), 1);
    assert_eq!(m_capped.hidden_ring_count, 4);

    // Expected remaining pace tick: 50% time remaining on 7d window -> ~50.0%
    s.quota.cards[0].windows[0].resets_at = Some(Utc::now() + chrono::Duration::seconds(302_400));
    let m_pace = s.dock_model();
    let exp = m_pace.visible_rings[0].expected_remaining_percent.unwrap();
    assert!((exp - 50.0).abs() < 1.0, "expected ~50%, got {exp}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn compute_model_speeds_splits_mid_turn_model_switch_and_never_borrows_last_response() {
    let now = Utc::now();
    let base_turn = |provider_id: &str, turn_id: &str, model: &str| ConversationTurn {
        provider_id: provider_id.into(),
        instance_label: "Codex".into(),
        session_id: "s1".into(),
        turn_id: turn_id.into(),
        model: Some(model.into()),
        effort: Some("high".into()),
        service_tier: None,
        project_name: None,
        title: None,
        codex_home: None,
        instance_remaining_percent: None,
        started_at: now - chrono::Duration::seconds(30),
        observed_at: now,
        input_tokens: Some(1000),
        cached_input_tokens: None,
        cache_write_tokens: None,
        output_tokens: 1000,
        elapsed_seconds: 30.0,
        completed: true,
        interrupted: false,
        stale: false,
        first_token_seconds: None,
        turn_avg_tok_s: Some(33.3),
        last_response_tok_s: Some(999.0),
        window_tok_s: 0.0,
        confirmed_tok_s: 0.0,
        estimated_tok_s: 0.0,
        turn_llm_output_tokens: 0,
        turn_llm_duration_secs: 0.0,
        turn_model_buckets: Vec::new(),
        phase: "completed".into(),
        cache_hit_percent: None,
    };

    // Turn 1: switched mid-turn from model-a (400 tok / 10s = 40 tok/s, max call 60) to model-b (600 tok / 5s = 120 tok/s, max call 150)
    let mut t_switch = base_turn("codex", "t1", "model-b");
    t_switch.turn_llm_output_tokens = 1000;
    t_switch.turn_llm_duration_secs = 15.0;
    t_switch.turn_model_buckets = vec![
        zgs_core::scanner::TurnModelLlmBucket {
            model: "model-a".into(),
            effort: Some("low".into()),
            output_tokens: 400,
            duration_secs: 10.0,
            sample_count: 2,
            max_call_tok_s: 60.0,
        },
        zgs_core::scanner::TurnModelLlmBucket {
            model: "model-b".into(),
            effort: Some("high".into()),
            output_tokens: 600,
            duration_secs: 5.0,
            sample_count: 2,
            max_call_tok_s: 150.0,
        },
    ];

    // Turn 2: completed turn with NO pure-LLM duration (only last_response_tok_s = 999.0) -> MUST be excluded!
    let t_no_llm = base_turn("codex", "t2", "model-c");

    // Turn 3: different provider with same model name -> stays separated by providerId!
    let mut t_other_prov = base_turn("agy", "t3", "model-b");
    t_other_prov.turn_llm_output_tokens = 500;
    t_other_prov.turn_llm_duration_secs = 10.0;
    t_other_prov.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
        model: "model-b".into(),
        effort: Some("high".into()),
        output_tokens: 500,
        duration_secs: 10.0,
        sample_count: 1,
        max_call_tok_s: 50.0,
    }];

    let rows = compute_model_speeds(&[t_switch, t_no_llm, t_other_prov]);
    assert_eq!(rows.len(), 3, "model-c without pure-LLM duration must be omitted");
    assert!(rows.iter().all(|r| r["model"].as_str() != Some("model-c")));

    let codex_a = rows
        .iter()
        .find(|r| r["providerId"] == "codex" && r["model"] == "model-a")
        .unwrap();
    assert!((codex_a["avgLlmTokS"].as_f64().unwrap() - 40.0).abs() < 0.01);
    assert!((codex_a["maxLlmTokS"].as_f64().unwrap() - 60.0).abs() < 0.01);
    assert!(codex_a["avgTurnTokS"].is_null(), "multi-model turn must not assign whole-turn wall speed to one bucket");

    let codex_b = rows
        .iter()
        .find(|r| r["providerId"] == "codex" && r["model"] == "model-b")
        .unwrap();
    assert!((codex_b["avgLlmTokS"].as_f64().unwrap() - 120.0).abs() < 0.01);
    assert!((codex_b["maxLlmTokS"].as_f64().unwrap() - 150.0).abs() < 0.01);

    let agy_b = rows
        .iter()
        .find(|r| r["providerId"] == "agy" && r["model"] == "model-b")
        .unwrap();
    assert!((agy_b["avgLlmTokS"].as_f64().unwrap() - 50.0).abs() < 0.01);

    // Over 12 global model combinations: a provider ranked #13+ MUST still be retained so single-provider filter works!
    let mut many_turns = Vec::new();
    for i in 0..13usize {
        let mut t = base_turn("codex", &format!("tc{i}"), &format!("codex-m{i}"));
        t.turn_llm_output_tokens = 2000;
        t.turn_llm_duration_secs = 10.0;
        t.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
            model: format!("codex-m{i}"),
            effort: None,
            output_tokens: 2000,
            duration_secs: 10.0,
            sample_count: 1,
            max_call_tok_s: 200.0,
        }];
        many_turns.push(t.clone());
        many_turns.push(t); // 2 samples each so all 13 codex rows rank above grok (1 sample)
    }
    let mut t_grok = base_turn("grok", "tg1", "grok-4");
    t_grok.turn_llm_output_tokens = 500;
    t_grok.turn_llm_duration_secs = 10.0;
    t_grok.turn_model_buckets = vec![zgs_core::scanner::TurnModelLlmBucket {
        model: "grok-4".into(),
        effort: None,
        output_tokens: 500,
        duration_secs: 10.0,
        sample_count: 1,
        max_call_tok_s: 50.0,
    }];
    many_turns.push(t_grok);
    let many_rows = compute_model_speeds(&many_turns);
    assert!(
        many_rows.iter().any(|r| r["providerId"] == "grok" && r["model"] == "grok-4"),
        "provider ranked past global #12 must still be retained for single-provider view"
    );
}

#[test]
fn merge_codex_local_telemetry_blocks_stale_resurrection_and_estimate_regression() {
    use zgs_core::providers::{QuotaCard, QuotaTokenEstimate};
    let reset = Utc::now() + chrono::Duration::days(5);
    let mk_est = |cap: i64, multi: bool| QuotaTokenEstimate {
        observed_tokens: 300_000_000,
        observed_span_percent: 15.0,
        covers_cycle_start: true,
        current_capacity_tokens: Some(cap),
        current_capacity_usd: None,
        average_capacity_tokens: None,
        calibrated_average_usd: None,
        median_capacity_tokens: Some(4_800_000_000),
        median_capacity_usd: None,
        max_capacity_tokens: None,
        completed_cycles: 1,
        calibrated_cycles: 1,
        capacity_tokens_min: None,
        capacity_tokens_max: None,
        capacity_usd_min: None,
        capacity_usd_max: None,
        preliminary: false,
        multi_device_partial: multi,
        local_coverage_percent: multi.then_some(45),
        model_estimates: Vec::new(),
        plan_baseline: None,
        source: "jsonl-closed-bucket".into(),
    };
    let fresh_card: QuotaCard = serde_json::from_value(serde_json::json!({
        "key": "codex.a",
        "provider": "codex",
        "label": "Codex",
        "badge": "pro",
        "accent": "#45bfa3",
        "active": true,
        "source": "local",
        "selector": "sel-a",
        "capturedAt": Utc::now(),
        "windows": [{
            "label": "7d",
            "usedPercent": 20.0,
            "resetsAt": reset,
            "durationSeconds": 604800,
            "unlimited": false,
            "tokenEstimate": mk_est(2_000_000_000, true),
        }]
    }))
    .unwrap();
    let mut stale_card = fresh_card.clone();
    stale_card.account_today_tokens = Some(200_000_000);
    stale_card.account_today_date = Some("2026-12-27".into());
    stale_card.account_today_source = Some("local-jsonl".into());
    stale_card.windows[0].token_estimate = Some(mk_est(4_000_000_000, false));

    // 1) Concurrent `refresh_all` incremented `revs.quota` from 10 -> 11: Loop 4 MUST skip merge!
    let mut quota = QuotaSnapshot {
        cards: vec![fresh_card.clone()],
        ..Default::default()
    };
    let mut rev = 11u64;
    assert!(!merge_codex_local_telemetry_into_quota(
        &mut quota,
        &mut rev,
        10,
        vec![stale_card.clone()],
    ));
    assert_eq!(rev, 11);
    assert_eq!(quota.cards[0].account_today_tokens, None);
    assert!(quota.cards[0].windows[0].token_estimate.as_ref().unwrap().multi_device_partial);

    // 2) Account selector switched even with matching rev: MUST NOT copy onto wrong account!
    let mut wrong_sel = stale_card.clone();
    wrong_sel.selector = Some("sel-other".into());
    assert!(!merge_codex_local_telemetry_into_quota(
        &mut quota,
        &mut rev,
        11,
        vec![wrong_sel],
    ));
    assert_eq!(rev, 11);
    assert_eq!(quota.cards[0].account_today_tokens, None);

    // 3) Matching rev & selector applies cleanly and increments rev.
    assert!(merge_codex_local_telemetry_into_quota(
        &mut quota,
        &mut rev,
        11,
        vec![stale_card],
    ));
    assert_eq!(rev, 12);
    assert_eq!(quota.cards[0].account_today_tokens, Some(200_000_000));
}

#[test]
fn quota_patch_rev_advances_on_settings_change_and_operation_reports_not_busy() {
    let tmp = std::env::temp_dir().join(format!("zgs-patch-rev-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(tmp.clone());
    paths.cockpit_dir = tmp.join("cockpit");
    paths.bridge_registry = tmp.join("bridge").join("instances.json");
    let mut s = SharedAppState::new(paths);
    s.quota.cards = vec![test_card("codex.a", "codex", 20.0, "local", Some("h1"))];
    s.revs.quota = 5;
    s.revs.settings = 2;
    s.revs.operation = 1;

    let mut sent = DomainRevs::default();
    let snap1: Value = serde_json::from_str(
        &s.build_webview_patch("quota", true, &mut sent, true).unwrap(),
    )
    .unwrap();
    let rev1 = snap1["parts"]["quota"]["rev"].as_u64().unwrap();
    assert_eq!(rev1, 7);
    assert_eq!(snap1["parts"]["quota"]["value"]["cardMeta"]["codex.a"]["hidden"], false);

    // Simulate hiding a card via settings change ONLY (even without bumping revs.quota):
    // quota part rev MUST still strictly increase so app.js never drops the update.
    let did = s.quota.cards[0].dock_item_id();
    s.settings.set_dock_item_hidden_with_aliases(&did, &["codex.a", "codex"], true);
    s.revs.settings += 1;
    let patch2: Value = serde_json::from_str(
        &s.build_webview_patch("quota", true, &mut sent, false).unwrap(),
    )
    .unwrap();
    let rev2 = patch2["parts"]["quota"]["rev"].as_u64().unwrap();
    assert!(rev2 > rev1, "quota rev must advance from {rev1}, got {rev2}");
    assert_eq!(patch2["parts"]["quota"]["value"]["cardMeta"]["codex.a"]["hidden"], true);

    // Clearing quota_in_flight before bumping revs.operation delivers quotaBusy=false.
    s.coords.quota_in_flight.store(false, Ordering::Release);
    s.revs.operation += 1;
    let patch3: Value = serde_json::from_str(
        &s.build_webview_patch("quota", true, &mut sent, false).unwrap(),
    )
    .unwrap();
    assert_eq!(patch3["parts"]["operation"]["value"]["quotaBusy"], false);
    assert_eq!(patch3["parts"]["operation"]["rev"], 2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn adaptive_ring_cap_preserves_in_use_floor_and_never_clamps_expanded_mode() {
    let tmp = std::env::temp_dir().join(format!("zgs-ring-cap-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(tmp.clone());
    paths.cockpit_dir = tmp.join("cockpit");
    paths.bridge_registry = tmp.join("bridge").join("instances.json");
    let mut s = SharedAppState::new(paths);
    s.settings.taskbar_docked = true;
    s.settings.glass_dock_max_rings = 6;
    s.quota.cards = vec![
        test_card("codex.1", "codex", 10.0, "local", Some("h1")),
        test_card("codex.2", "codex", 20.0, "cockpit", Some("h2")),
        test_card(
            "cockpit:antigravity:u1",
            "antigravity",
            15.0,
            "cockpit-cache",
            Some("4BE83DEA76C4144C492F438E6B39D2CE3A78F70D465D809BFE3CE6EE64BE7987"),
        ),
        test_card(
            "cockpit:antigravity:u2",
            "antigravity",
            25.0,
            "cockpit-cache",
            Some("FDA1E9EF2718EFE81928F9C28C9CC9ED2144E38D33BFAA948923BEEE4D19EE60"),
        ),
        test_card("codex.idle", "codex", 50.0, "cockpit", Some("h_idle")),
    ];
    // Note: `test_card` uses badge "Pro"; include "pro" in antigravity visible tiers for test cards.
    s.settings.antigravity_dock_visible_tiers = Some(vec!["pro".into(), "ultra".into()]);
    s.activity = UsageActivitySnapshot {
        home_selectors: Default::default(),
        provider_active: [
            ("codex".into(), Some(true)),
            ("antigravity".into(), Some(true)),
        ]
        .into_iter()
        .collect(),
        active_antigravity_identities: Some(
            ["4be83dea76c4144c".into(), "fda1e9ef2718efe8".into()]
                .into_iter()
                .collect(),
        ),
        active_codex_selectors: Some(["codex.1".into(), "codex.2".into()].into_iter().collect()),
        active_codex_identities: HashSet::new(),
        active_grok_identities: HashSet::new(),
    };

    let synthetic_width = |_st: &SharedAppState, c: usize| 186 + (c as i32) * 32;

    // 1) Narrow 127 DIP RDP taskbar in collapsed mode: floors adaptive cap at 4 in-use rings (never 0!)
    s.settings.glass_dock_expanded = false;
    assert!(apply_adaptive_taskbar_ring_cap(
        &mut s,
        Some(127),
        true,
        false,
        false,
        synthetic_width
    ));
    assert_eq!(s.adaptive_ring_cap, Some(4));
    let m_col = s.dock_model();
    assert_eq!(m_col.visible_rings.len(), 4);
    assert_eq!(m_col.hidden_ring_count, 1);
    assert_eq!(s.collapsed_overflow_stats(), (4, 1));

    // 2) Even if a stale `Some(0)` existed before expanding, expanded mode clears it and renders all 5 rings!
    s.adaptive_ring_cap = Some(0);
    s.settings.glass_dock_expanded = true;
    let m_before_clear = s.dock_model();
    assert_eq!(m_before_clear.visible_rings.len(), 5);
    assert!(apply_adaptive_taskbar_ring_cap(
        &mut s,
        Some(127),
        true,
        true,
        false,
        synthetic_width
    ));
    assert_eq!(s.adaptive_ring_cap, None);

    // 3) Missing `clear_lw` (`None`) clears stale adaptive cap instead of leaving `Some(0)` stuck.
    s.adaptive_ring_cap = Some(0);
    s.settings.glass_dock_expanded = false;
    assert!(apply_adaptive_taskbar_ring_cap(
        &mut s,
        None,
        true,
        false,
        false,
        synthetic_width
    ));
    assert_eq!(s.adaptive_ring_cap, None);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn refresh_turns_preserves_cached_activity_on_throttled_ticks_and_drag_handles_none_point() {
    let tmp = std::env::temp_dir().join(format!("zgs-throttle-test-{}", uuid::Uuid::new_v4().simple()));
    let mut paths = AppPaths::for_data_dir(tmp.clone());
    paths.cockpit_dir = tmp.join("cockpit");
    paths.bridge_registry = tmp.join("bridge").join("instances.json");
    let mut s = SharedAppState::new(paths);
    let now = Utc::now();
    let mut card = test_card("codex.main", "codex", 35.0, "local", Some("h1"));
    card.windows[0].resets_at = Some(now + chrono::Duration::days(4));
    s.quota.cards = vec![card];
    s.activity.home_selectors.insert("home-a".into(), "codex.main".into());

    let mk_turn = |out_tok: i64| ConversationTurn {
        provider_id: "codex".into(),
        instance_label: "Codex".into(),
        session_id: "s1".into(),
        turn_id: "t1".into(),
        model: Some("gpt-5".into()),
        effort: None,
        service_tier: None,
        project_name: None,
        title: Some("Task".into()),
        codex_home: Some("home-a".into()),
        instance_remaining_percent: None,
        started_at: now - chrono::Duration::seconds(10),
        observed_at: now,
        input_tokens: Some(1000),
        cached_input_tokens: None,
        cache_write_tokens: None,
        output_tokens: out_tok,
        elapsed_seconds: 10.0,
        completed: false,
        interrupted: false,
        stale: false,
        first_token_seconds: None,
        turn_avg_tok_s: None,
        last_response_tok_s: None,
        window_tok_s: 10.0,
        confirmed_tok_s: 10.0,
        estimated_tok_s: 0.0,
        turn_llm_output_tokens: 0,
        turn_llm_duration_secs: 0.0,
        turn_model_buckets: Vec::new(),
        phase: "generating".into(),
        cache_hit_percent: None,
    };

    // Pass 1 with explicit activity snapshot, Pass 2 throttled (activity = None):
    // ring remaining % and observed token delta MUST stay populated without flickering!
    let snap = s.activity.clone();
    s.refresh_turns(vec![mk_turn(200)], Some(&snap));
    assert_eq!(s.turns[0].instance_remaining_percent, Some(65.0));

    s.refresh_turns(vec![mk_turn(500)], None);
    assert_eq!(s.turns[0].instance_remaining_percent, Some(65.0));

    // Scrollbar drag start with point=None must return false without panicking even when pointer was over bar.
    s.preview.select(PreviewTarget::Rate, true);
    s.turns = (0..8).map(|i| {
        let mut t = mk_turn(100 + i);
        t.session_id = format!("s{i}");
        t
    }).collect();
    s.preview.pointer = Some((622, 120));
    assert!(!s.drag_preview(None, true, false));

    // eligible_in_use_ring_count must match partition_eligible_dock_rings().0.len()
    s.activity.provider_active.insert("codex".into(), Some(true));
    s.activity.active_codex_selectors = Some(["codex.main".into()].into_iter().collect());
    assert_eq!(s.eligible_in_use_ring_count(), s.partition_eligible_dock_rings().0.len());
    assert_eq!(s.eligible_in_use_ring_count(), 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sleep_or_shutdown_has_no_lost_wakeup_race() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // 1) Pre-signaled shutdown (notify_waiters already fired before sleep_or_shutdown):
        //    must return immediately instead of waiting 30s.
        let coords = Arc::new(RuntimeCoords::default());
        coords.shutdown.store(true, Ordering::Release);
        coords.shutdown_notify.notify_waiters();
        let t0 = Instant::now();
        assert!(sleep_or_shutdown(&coords, Duration::from_secs(30)).await);
        assert!(
            sleep_or_wake_or_shutdown(&coords, &coords.quota_wake, Duration::from_secs(30))
                .await
        );
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "pre-signaled shutdown should wake immediately, took {:?}",
            t0.elapsed()
        );

        // 2) Concurrent shutdown while parked in sleep_or_shutdown + sleep_or_wake_or_shutdown.
        let coords2 = Arc::new(RuntimeCoords::default());
        let c_a = coords2.clone();
        let c_b = coords2.clone();
        let waiter_a = tokio::spawn(async move {
            sleep_or_shutdown(&c_a, Duration::from_secs(30)).await
        });
        let waiter_b = tokio::spawn(async move {
            sleep_or_wake_or_shutdown(&c_b, &c_b.quota_wake, Duration::from_secs(30)).await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let t1 = Instant::now();
        coords2.shutdown.store(true, Ordering::Release);
        coords2.shutdown_notify.notify_waiters();
        assert!(waiter_a.await.unwrap());
        assert!(waiter_b.await.unwrap());
        assert!(
            t1.elapsed() < Duration::from_secs(1),
            "concurrent shutdown should wake promptly, took {:?}",
            t1.elapsed()
        );

        // 3) Normal quota_wake and timeout return false while shutdown is unset.
        let coords3 = Arc::new(RuntimeCoords::default());
        coords3.quota_wake.notify_one();
        assert!(
            !sleep_or_wake_or_shutdown(&coords3, &coords3.quota_wake, Duration::from_secs(30))
                .await
        );
        assert!(!sleep_or_shutdown(&coords3, Duration::from_millis(5)).await);
    });
}

#[test]
fn settings_save_bg_ignores_status_cache_rev_bumps_and_persists_toggle_off() {
    let tmp = std::env::temp_dir().join(format!(
        "zgs-settings-rev-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut paths = AppPaths::for_data_dir(tmp.clone());
    paths.cockpit_dir = tmp.join("cockpit");
    paths.bridge_registry = tmp.join("bridge").join("instances.json");
    let state = Arc::new(RwLock::new(SharedAppState::new(paths.clone())));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 1) Toggle mailSyncEnabled ON via WebView bridge (which spawns both save_settings_bg and
    //    refresh_mail_sync_status_cache). Extra status cache refreshes bump revs.settings only,
    //    never app_settings_rev, so save_settings_bg MUST still update s.settings.base!
    handle_webview_message(
        &state,
        0,
        rt.handle(),
        r#"{"action":"setSetting","key":"mailSyncEnabled","value":true}"#,
    );
    refresh_mail_sync_status_cache(&state, 0);
    refresh_mail_sync_status_cache(&state, 0);

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if read_state(&state).settings.committed().mail_sync_enabled {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        read_state(&state).settings.committed().mail_sync_enabled,
        "base settings must advance to mail_sync_enabled=true even when revs.settings bumped"
    );

    // 2) Now toggle mailSyncEnabled OFF: because base is fresh (true), save_merged MUST write false!
    handle_webview_message(
        &state,
        0,
        rt.handle(),
        r#"{"action":"setSetting","key":"mailSyncEnabled","value":false}"#,
    );
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline2 {
        if !read_state(&state).settings.committed().mail_sync_enabled {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(!read_state(&state).settings.committed().mail_sync_enabled);
    let on_disk = AppSettings::load_checked(&paths).expect("settings persisted");
    assert!(
        !on_disk.mail_sync_enabled,
        "mailSyncEnabled toggle-off must persist instead of reverting to true"
    );

    rt.shutdown_timeout(Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn mail_sync_commit_and_url_validation_and_ipc_guards() {
    use zgs_core::settings::ManualSubscription;

    let tmp = std::env::temp_dir().join(format!(
        "zgs-ipc-guard-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let mut paths = AppPaths::for_data_dir(tmp.clone());
    paths.cockpit_dir = tmp.join("cockpit");
    paths.bridge_registry = tmp.join("bridge").join("instances.json");
    let state = Arc::new(RwLock::new(SharedAppState::new(paths.clone())));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 1) Invalid resetForecastFeedUrl must NOT bump app_settings_rev or write settings.json.
    let rev_before = read_state(&state).app_settings_rev;
    handle_webview_message(
        &state,
        0,
        rt.handle(),
        r#"{"action":"setSetting","key":"resetForecastFeedUrl","value":"ftp://invalid.example/feed.json"}"#,
    );
    assert_eq!(read_state(&state).app_settings_rev, rev_before);
    assert_eq!(read_state(&state).operation.status, "error");
    assert!(read_state(&state).settings.reset_forecast_feed_url.is_empty());
    assert!(
        !paths.settings_path().exists(),
        "invalid URL must not invoke save_settings_bg"
    );

    // 1b) openComputeCenter returns the pinned Zero OS Compute Center URL ignoring untrusted payload fields.
    let cmd = handle_webview_message(
        &state,
        0,
        rt.handle(),
        r#"{"action":"openComputeCenter","url":"https://evil.example/"}"#,
    );
    assert!(
        matches!(cmd, Some(UiCommand::OpenUrl(ref u)) if u == "https://ops.zerogamestudio.com/#/compute-dashboard"),
        "expected pinned Compute Center URL, got {cmd:?}"
    );

    // 2) commit_mail_sync_subscriptions commits cleanly under SETTINGS_WRITER, bumps app_settings_rev,
    //    and refuses to write when settings_write_protected is true.
    let sub = ManualSubscription {
        active_until: "2027-06-01".into(),
        renew_cycle: "monthly".into(),
        updated_at: None,
        source: Some("mail-sync".into()),
        email_date: None,
    };
    let rev_pre = read_state(&state).app_settings_rev;
    assert!(commit_mail_sync_subscriptions(
        &state,
        &paths,
        &[("antigravity:u1".into(), sub.clone())],
    ));
    assert_eq!(read_state(&state).app_settings_rev, rev_pre + 1);
    assert!(
        read_state(&state)
            .settings
            .account_subscriptions
            .contains_key("antigravity:u1")
    );
    write_state(&state).settings_write_protected = true;
    assert!(!commit_mail_sync_subscriptions(
        &state,
        &paths,
        &[("antigravity:u2".into(), sub)],
    ));
    assert!(
        !read_state(&state)
            .settings
            .account_subscriptions
            .contains_key("antigravity:u2")
    );
    write_state(&state).settings_write_protected = false;

    // 3) IPC plugin.setEnabled + mailSync configure/run guards.
    rt.block_on(verify_ipc_plugin_toggle_and_mail_sync_guards(
        state.clone(),
        &paths,
        rt.handle().clone(),
    ));

    rt.shutdown_timeout(Duration::from_secs(1));
    let _ = std::fs::remove_dir_all(&tmp);
}

async fn verify_ipc_plugin_toggle_and_mail_sync_guards(
    state: Arc<RwLock<SharedAppState>>,
    paths: &AppPaths,
    rt_handle: tokio::runtime::Handle,
) {
    use zgs_core::ipc::{API_SCHEMA_VERSION, ApiRequestEnvelope};

    // IPC plugin.setEnabled returns additive ModuleInfo + pluginId.
    let req = ApiRequestEnvelope {
        schema_version: API_SCHEMA_VERSION,
        request_id: "r-plugin".into(),
        method: "plugin.setEnabled".into(),
        params: Some(json!({"pluginId": "zgstokenbar.monitor.router", "enabled": true})),
    };
    let resp = handle_ipc_request(state.clone(), 1, rt_handle.clone(), req).await;
    assert!(resp.ok, "plugin.setEnabled failed: {:?}", resp.error);
    let data = resp.result.unwrap();
    assert_eq!(data["pluginId"], "zgstokenbar.monitor.router");
    assert_eq!(data["id"], "zgstokenbar.monitor.router");
    assert_eq!(data["enabled"], true);
    assert!(data["displayName"].is_string());

    // accounts.mailSync configure validates pollMinutes BEFORE touching DPAPI vault.
    let fixture_app_pw = "a".repeat(16);
    let bad_cfg = ApiRequestEnvelope {
        schema_version: API_SCHEMA_VERSION,
        request_id: "r-ms-bad".into(),
        method: "accounts.mailSync".into(),
        params: Some(json!({
            "action": "configure",
            "email": "test@gmail.com",
            "password": fixture_app_pw,
            "pollMinutes": 5
        })),
    };
    let resp_bad = handle_ipc_request(state.clone(), 1, rt_handle.clone(), bad_cfg).await;
    assert!(!resp_bad.ok);
    assert_eq!(
        resp_bad.error.as_ref().map(|e| e.code.as_str()),
        Some("invalid_arguments")
    );
    assert!(
        !paths.data_dir.join("mail-sync-accounts.dpapi").exists(),
        "vault must not be written when pollMinutes validation fails"
    );

    // accounts.mailSync run checks settings_write_protected BEFORE advancing watermark.
    write_state(&state).settings_write_protected = true;
    let run_req = ApiRequestEnvelope {
        schema_version: API_SCHEMA_VERSION,
        request_id: "r-ms-run".into(),
        method: "accounts.mailSync".into(),
        params: Some(json!({"action": "run", "dryRun": false})),
    };
    let resp_run = handle_ipc_request(state.clone(), 1, rt_handle, run_req).await;
    assert!(!resp_run.ok);
    assert_eq!(
        resp_run.error.as_ref().map(|e| e.code.as_str()),
        Some("settings_unavailable")
    );
    assert!(
        !paths.data_dir.join("mail-sync-state.json").exists(),
        "mail-sync-state.json watermark must not be created when settings are write-protected"
    );
}
