//! Permanent graduation invariants for Codex quota attribution, calibration baselines,
//! plan alias normalization, snapshot stabilization, and CT-EWLS consumption pace.
//!
//! Every invariant here corresponds directly to a real production failure mode observed
//! against upstream Codex CLI logs and OpenAI `/wham/usage` responses.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Duration, Local, Utc};
use serde_json::{Map, json};
use zgs_core::paths::{AppPaths, codex_account_selector};
use zgs_core::providers::quota_calibration::{
    ACCOUNT_TODAY_SOURCE_LOCAL_JSONL, refresh_and_apply,
};
use zgs_core::providers::quota_tokens::{
    CodexQuotaTokenTracker, ModelCapacitySample, normalize_codex_plan,
};
use zgs_core::providers::strategy::{
    QuotaRateHistory, QuotaRateSample, QuotaSnapshotStabilizer, compute_pace_info_observed,
    lookup_previous_reset, update_codex_reset_history, window_duration_ticks,
};
use zgs_core::providers::{QuotaCard, QuotaWindow, refresh_codex_local_telemetry};

fn temp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "zgs-codex-grad-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn mk_win(label: &str, used_percent: Option<f64>, resets_at: Option<DateTime<Utc>>, duration_seconds: i64) -> QuotaWindow {
    QuotaWindow {
        label: label.into(),
        used_percent,
        resets_at,
        duration_seconds,
        unlimited: false,
        previous_reset: None,
        pace_hint: None,
        pace: None,
        token_estimate: None,
    }
}

fn mk_codex_card(
    selector: &str,
    plan: &str,
    used_7d: f64,
    reset_7d: DateTime<Utc>,
    captured_at: DateTime<Utc>,
) -> QuotaCard {
    QuotaCard {
        key: selector.into(),
        provider: "codex".into(),
        label: "Codex".into(),
        badge: Some(plan.into()),
        accent: "#45bfa3".into(),
        active: true,
        account_hint: None,
        selector: Some(selector.into()),
        identity_hash: None,
        source: "local".into(),
        windows: vec![mk_win("7d", Some(used_7d), Some(reset_7d), 604_800)],
        balance_text: None,
        credits_balance: None,
        subscription_active_until: None,
        benefits: Default::default(),
        reset_cards: None,
        account_today_tokens: None,
        account_today_date: None,
        account_today_source: None,
        account_lifetime_tokens: None,
        captured_at: Some(captured_at),
        attempted_at: Some(captured_at),
        error: None,
    }
}

fn mk_tc(ts: DateTime<Utc>, cum_all: i64, pct: f64, reset_epoch: i64) -> String {
    json!({
        "timestamp": ts.to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": {
                    "total_tokens": cum_all,
                    "input_tokens": cum_all * 9 / 10,
                    "cached_input_tokens": cum_all * 8 / 10
                },
                "last_token_usage": { "input_tokens": 100_000 }
            },
            "rate_limits": {
                "limit_id": "codex",
                "plan_type": "pro",
                "primary": { "used_percent": pct, "window_minutes": 10080, "resets_at": reset_epoch }
            }
        }
    })
    .to_string()
}

#[test]
fn codex_graduation_conservation_under_close_resets_nested_drifts_and_plan_aliases() {
    let root = temp_dir("conservation");
    let home_a = root.join("home-a");
    let home_b = root.join("home-b");
    fs::create_dir_all(home_a.join("sessions")).unwrap();
    fs::create_dir_all(home_b.join("sessions")).unwrap();
    let bridge_dir = root.join("bridge");
    fs::create_dir_all(&bridge_dir).unwrap();
    let bridge_file = bridge_dir.join("instances.json");
    fs::write(
        &bridge_file,
        json!({ "instances": [{ "codexHome": home_b.to_string_lossy() }] }).to_string(),
    )
    .unwrap();

    let mut paths = AppPaths::for_data_dir(root.join("data"));
    paths.codex_home = home_a.clone();
    paths.cockpit_dir = root.join("cockpit");
    paths.agy_dir = root.join("agy");
    paths.claude_dir = root.join("claude");
    paths.grok_dir = root.join("grok");
    paths.bridge_registry = bridge_file;
    fs::create_dir_all(&paths.data_dir).unwrap();

    // Active home owners: A in home_a, B in home_b (after C & D ran earlier in the same homes).
    fs::write(
        home_a.join("auth.json"),
        r#"{"tokens":{"access_token":"t1","account_id":"grad-acct-a"}}"#,
    )
    .unwrap();
    fs::write(
        home_b.join("auth.json"),
        r#"{"tokens":{"access_token":"t2","account_id":"grad-acct-b"}}"#,
    )
    .unwrap();

    let sel_a = codex_account_selector("grad-acct-a");
    let sel_b = codex_account_selector("grad-acct-b");
    let sel_c = codex_account_selector("grad-acct-c");
    let sel_d = codex_account_selector("grad-acct-d");

    let now = Utc::now();
    let today_noon = now
        .with_timezone(&Local)
        .date_naive()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .single()
        .unwrap()
        .with_timezone(&Utc);

    // Production close-pair geometry: A/B 74s apart, C/D 69s apart.
    let reset_a = now + Duration::days(6);
    let reset_b = reset_a + Duration::seconds(74);
    let reset_c = now + Duration::days(5);
    let reset_d = reset_c + Duration::seconds(69);

    let turn_ctx = |ts: DateTime<Utc>| {
        json!({
            "timestamp": ts.to_rfc3339(),
            "type": "turn_context",
            "payload": { "model": "gpt-6.3-astra", "service_tier": "standard" }
        })
        .to_string()
    };

    // Home A main rollout (A): opening +386s, 0..=16 ticks, sandwiched +33/+61/+74(fluke)/+145/+192/+211/+336, tail +226s.
    let mut la = vec![turn_ctx(today_noon - Duration::minutes(15))];
    let mut ca = 0_i64;
    ca += 500_000;
    la.push(mk_tc(today_noon - Duration::minutes(10), ca, 0.0, reset_a.timestamp() + 386));
    for pct in 0..=16 {
        ca += 48_000_000;
        la.push(mk_tc(
            today_noon + Duration::seconds(pct as i64 * 10),
            ca,
            pct as f64,
            reset_a.timestamp(),
        ));
        if pct == 5 {
            for (off, d) in [(1, 145), (2, 192), (3, 211), (4, 336)] {
                ca += 200_000;
                la.push(mk_tc(
                    today_noon + Duration::seconds(pct as i64 * 10 + off),
                    ca,
                    pct as f64,
                    reset_a.timestamp() + d,
                ));
            }
        }
        if pct == 10 {
            for (off, d) in [(1, 33), (2, 61), (3, 74)] {
                ca += 200_000;
                la.push(mk_tc(
                    today_noon + Duration::seconds(pct as i64 * 10 + off),
                    ca,
                    pct as f64,
                    reset_a.timestamp() + d,
                ));
            }
        }
    }
    ca += 500_000;
    la.push(mk_tc(today_noon + Duration::seconds(170), ca, 16.0, reset_a.timestamp() + 226));
    fs::write(home_a.join("sessions").join("rollout-a.jsonl"), la.join("\n") + "\n").unwrap();

    // Standalone 1-event forward-drifted subagent file in Home A (+145s = +71s from B).
    let solo_a = 1_200_000_i64;
    fs::write(
        home_a.join("sessions").join("rollout-a-solo.jsonl"),
        mk_tc(today_noon + Duration::minutes(5), solo_a, 16.0, reset_a.timestamp() + 145) + "\n",
    )
    .unwrap();

    // Home B main rollout (B): 0..=16 ticks at reset_b+1s plus +427s & +783s drifts.
    let mut lb = vec![turn_ctx(today_noon - Duration::minutes(15))];
    let mut cb = 0_i64;
    for pct in 0..=16 {
        cb += 47_000_000;
        lb.push(mk_tc(
            today_noon + Duration::seconds(pct as i64 * 10),
            cb,
            pct as f64,
            reset_b.timestamp() + 1,
        ));
        if pct == 8 {
            for (off, d) in [(1, 427), (2, 783)] {
                cb += 300_000;
                lb.push(mk_tc(
                    today_noon + Duration::seconds(pct as i64 * 10 + off),
                    cb,
                    pct as f64,
                    reset_b.timestamp() + d,
                ));
            }
        }
    }
    fs::write(home_b.join("sessions").join("rollout-b.jsonl"), lb.join("\n") + "\n").unwrap();

    // Earlier depleted C in Home A with nested +6s/+12s/+6s forward-drift chain hitting C's +1s known reset.
    let mut lc = vec![turn_ctx(today_noon - Duration::hours(3))];
    let mut cc = 0_i64;
    for (idx, pct) in [94.0, 95.0, 96.0].into_iter().enumerate() {
        cc += 48_000_000;
        lc.push(mk_tc(
            today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60),
            cc,
            pct,
            reset_c.timestamp(),
        ));
        if pct == 95.0 {
            for (off, d, tok) in [(5, 6, 500_000), (10, 12, 300_000), (15, 6, 400_000)] {
                cc += tok;
                lc.push(mk_tc(
                    today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60 + off),
                    cc,
                    95.0,
                    reset_c.timestamp() + d,
                ));
            }
        }
    }
    fs::write(home_a.join("sessions").join("rollout-c.jsonl"), lc.join("\n") + "\n").unwrap();

    // Earlier depleted D in Home B with +115s & +444s drifts.
    let mut ld = vec![turn_ctx(today_noon - Duration::hours(3))];
    let mut cd = 0_i64;
    for (idx, pct) in [97.0, 98.0, 100.0].into_iter().enumerate() {
        cd += 50_000_000;
        ld.push(mk_tc(
            today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60),
            cd,
            pct,
            reset_d.timestamp(),
        ));
        if pct == 98.0 {
            for (off, d) in [(5, 115), (10, 444)] {
                cd += 350_000;
                ld.push(mk_tc(
                    today_noon - Duration::hours(2) + Duration::seconds(idx as i64 * 60 + off),
                    cd,
                    98.0,
                    reset_d.timestamp() + d,
                ));
            }
        }
    }
    fs::write(home_b.join("sessions").join("rollout-d.jsonl"), ld.join("\n") + "\n").unwrap();

    let total_expected_today = (ca + solo_a) + cb + cc + cd;

    let mut tracker = CodexQuotaTokenTracker::load(&paths);
    // Pre-seed C's +1s server-jitter known reset.
    let c_jitter = mk_codex_card(&sel_c, "pro", 95.0, reset_c + Duration::seconds(1), now);
    tracker.record_known_resets_from_cards(&[c_jitter]);

    // Mix raw JWT/Cockpit plan aliases across cards (as happens on transient network timeouts).
    let mut cards = vec![
        mk_codex_card(&sel_a, "chatgptpro", 20.0, reset_a, now),
        mk_codex_card(&sel_b, "pro", 20.0, reset_b, now),
        mk_codex_card(&sel_c, "ChatGPT_Pro", 100.0, reset_c, now),
        mk_codex_card(&sel_d, "chatgpt-pro", 100.0, reset_d, now),
    ];
    refresh_and_apply(&paths, &mut cards, &mut tracker, &Map::new(), now);

    // 1) Exact per-account attribution AND 100.00% global conservation.
    assert_eq!(cards[0].account_today_tokens, Some(ca + solo_a));
    assert_eq!(cards[1].account_today_tokens, Some(cb));
    assert_eq!(cards[2].account_today_tokens, Some(cc));
    assert_eq!(cards[3].account_today_tokens, Some(cd));
    let attributed_sum: i64 = cards.iter().filter_map(|c| c.account_today_tokens).sum();
    assert_eq!(attributed_sum, total_expected_today, "global token conservation violated");
    for c in &cards {
        assert_eq!(
            c.account_today_source.as_deref(),
            Some(ACCOUNT_TODAY_SOURCE_LOCAL_JSONL)
        );
    }

    // 2) Calibrated closed-bucket capacity accuracy for both active accounts.
    let ea = tracker
        .estimate_for(&sel_a, Some(&sel_a), "7d", 604_800, Some(reset_a))
        .expect("A calibrated");
    let eb = tracker
        .estimate_for(&sel_b, Some(&sel_b), "7d", 604_800, Some(reset_b))
        .expect("B calibrated");
    assert!((4_750_000_000..=4_900_000_000).contains(&ea.current_capacity_tokens.unwrap()));
    assert!((4_650_000_000..=4_800_000_000).contains(&eb.current_capacity_tokens.unwrap()));

    // 3) Zero cross-account bleed when A is removed from cards altogether.
    let mut cards_no_a = vec![
        mk_codex_card(&sel_b, "pro", 20.0, reset_b, now),
        mk_codex_card(&sel_c, "pro", 100.0, reset_c, now),
        mk_codex_card(&sel_d, "pro", 100.0, reset_d, now),
    ];
    refresh_and_apply(&paths, &mut cards_no_a, &mut tracker, &Map::new(), now);
    assert_eq!(cards_no_a[0].account_today_tokens, Some(cb));
    assert_eq!(cards_no_a[1].account_today_tokens, Some(cc));
    assert_eq!(cards_no_a[2].account_today_tokens, Some(cd));

    // 4) Local telemetry refresh against disk `quota-cache.json` carrying legacy `"chatgptpro"`
    //    normalizes and patches exact per-account totals without clobbering fresher disk state.
    let cache_doc = json!({
        "cards": [
            {
                "key": sel_a,
                "provider": "codex",
                "label": "Codex · 1",
                "badge": "chatgptpro",
                "selector": sel_a,
                "windows": [{ "label": "7d", "usedPercent": 20.0, "resetsAt": reset_a, "durationSeconds": 604800 }],
                "capturedAt": now
            },
            {
                "key": sel_b,
                "provider": "codex",
                "label": "Codex · 2",
                "badge": "pro",
                "selector": sel_b,
                "windows": [{ "label": "7d", "usedPercent": 20.0, "resetsAt": reset_b, "durationSeconds": 604800 }],
                "capturedAt": now
            },
            {
                "key": sel_c,
                "provider": "codex",
                "label": "Codex · 3",
                "badge": "ChatGPT_Pro",
                "selector": sel_c,
                "windows": [{ "label": "7d", "usedPercent": 100.0, "resetsAt": reset_c, "durationSeconds": 604800 }],
                "capturedAt": now
            },
            {
                "key": sel_d,
                "provider": "codex",
                "label": "Codex · 4",
                "badge": "chatgpt-pro",
                "selector": sel_d,
                "windows": [{ "label": "7d", "usedPercent": 100.0, "resetsAt": reset_d, "durationSeconds": 604800 }],
                "capturedAt": now
            }
        ],
        "capturedAt": now,
        "codexResetHistory": {}
    });
    fs::write(paths.quota_cache_path(), serde_json::to_vec(&cache_doc).unwrap()).unwrap();
    let mut mem_cards = vec![
        mk_codex_card(&sel_a, "chatgptpro", 20.0, reset_a, now),
        mk_codex_card(&sel_b, "pro", 20.0, reset_b, now),
        mk_codex_card(&sel_c, "ChatGPT_Pro", 100.0, reset_c, now),
        mk_codex_card(&sel_d, "chatgpt-pro", 100.0, reset_d, now),
    ];
    assert!(refresh_codex_local_telemetry(&paths, &mut mem_cards, now));
    assert_eq!(mem_cards[0].account_today_tokens, Some(ca + solo_a));
    assert_eq!(mem_cards[1].account_today_tokens, Some(cb));
    assert_eq!(mem_cards[2].account_today_tokens, Some(cc));
    assert_eq!(mem_cards[3].account_today_tokens, Some(cd));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn codex_graduation_baseline_regime_purity_and_idle_flood_hygiene() {
    let root = temp_dir("baseline");
    let paths = AppPaths::for_data_dir(root.clone());
    let now = Utc::now();
    let ticks_7d = 604_800 * 10_000_000_i64;
    let locked = now + Duration::days(6);
    let old_regime = now - Duration::days(9);

    let mut flood_known = Vec::new();
    for step in (1..=15).rev() {
        flood_known.push((locked - Duration::minutes(step * 5)).to_rfc3339());
    }
    flood_known.push(locked.to_rfc3339());

    let seeded = json!({
        "schemaVersion": 1,
        "series": [
            {
                "cardKey": "codex.g1",
                "windowLabel": "7d",
                "durationTicks": ticks_7d,
                "calibration": {
                    "version": 2,
                    "plan": "chatgptpro",
                    "samples": [
                        {
                            "resetsAt": old_regime.to_rfc3339(),
                            "spanPercent": 80,
                            "capacityTokens": 1_362_700_000_i64,
                            "capacityUsd": 2_728.6,
                            "models": [{
                                "model": "gpt-6.3-astra",
                                "spanPercent": 80,
                                "capacityTokens": 1_362_700_000_i64,
                                "capacityUsd": 2_728.6
                            }],
                            "updatedAt": old_regime.to_rfc3339()
                        },
                        {
                            "resetsAt": locked.to_rfc3339(),
                            "spanPercent": 52,
                            "capacityTokens": 4_891_900_000_i64,
                            "capacityUsd": 9_720.5,
                            "models": [{
                                "model": "gpt-6.3-astra",
                                "spanPercent": 52,
                                "capacityTokens": 4_891_900_000_i64,
                                "capacityUsd": 9_720.5
                            }],
                            "updatedAt": now.to_rfc3339()
                        }
                    ],
                    "knownResets": flood_known
                }
            }
        ]
    });
    fs::write(
        paths.codex_quota_token_history_path(),
        serde_json::to_vec_pretty(&seeded).unwrap(),
    )
    .unwrap();

    let mut tracker = CodexQuotaTokenTracker::load(&paths);
    // 1) Idle flood collapsed, plan normalized, stale 3.6x sample evicted on load.
    let kr = tracker.known_resets_for("codex.g1", "codex.g1");
    assert!(!kr.is_empty() && kr.iter().all(|&(_, ts)| ts == locked.timestamp()));
    let est = tracker
        .estimate_for("codex.g1", None, "7d", 604_800, Some(locked))
        .expect("clean pro estimate");
    assert_eq!(est.calibrated_cycles, 1);
    assert_eq!(est.median_capacity_tokens, Some(4_891_900_000));
    assert!((est.calibrated_average_usd.unwrap() - 9_720.5).abs() < 0.1);

    // 2) Re-inserting superseded pre-regime sample during 21d rescan is rejected (no write storm).
    assert!(!tracker.record_calibrated_cycle_with_models(
        "codex.g1",
        "7d",
        ticks_7d,
        Some("pro"),
        old_regime,
        80,
        Some(1_362_700_000),
        Some(2_728.6),
        vec![ModelCapacitySample {
            model: "gpt-6.3-astra".into(),
            span_percent: 80,
            capacity_tokens: Some(1_362_700_000),
            capacity_usd: Some(2_728.6),
        }],
        now,
    ));

    // 3) Plan aliases NEVER wipe calibration, while real cross-window tier switch (`pro 7d` -> `free 1d`) DOES.
    let alias_card = mk_codex_card("codex.g1", "ChatGPT_Pro", 52.0, locked, now);
    assert!(tracker.record_known_resets_from_cards(std::slice::from_ref(&alias_card))); // persists dirty_on_load once
    assert!(!tracker.record_known_resets_from_cards(&[alias_card])); // idempotent
    assert_eq!(
        tracker
            .estimate_for("codex.g1", None, "7d", 604_800, Some(locked))
            .unwrap()
            .calibrated_cycles,
        1
    );

    // Add 2 peer Pro accounts + 1 lone stale outlier account -> `plan_baseline` excludes outlier.
    for (acct, tok, usd) in [
        ("codex.g2", 4_840_000_000_i64, 9_680.0_f64),
        ("codex.g3", 4_870_000_000, 9_740.0),
        ("codex.g_stale", 1_350_000_000, 2_700.0),
    ] {
        assert!(tracker.record_calibrated_cycle_with_models(
            acct,
            "7d",
            ticks_7d,
            Some("pro"),
            locked - Duration::days(1),
            50,
            Some(tok),
            Some(usd),
            vec![ModelCapacitySample {
                model: "gpt-6.3-astra".into(),
                span_percent: 50,
                capacity_tokens: Some(tok),
                capacity_usd: Some(usd),
            }],
            now,
        ));
    }
    let est_pb = tracker
        .estimate_for("codex.g1", None, "7d", 604_800, Some(locked))
        .unwrap();
    let pb = est_pb.plan_baseline.expect("pro planBaseline");
    assert!(pb.average_capacity_usd.unwrap() > 9_650.0);
    assert!(pb.models[0].average_capacity_tokens.unwrap() > 4_800_000_000);

    // Real downgrade `pro` -> `free` (reporting only `1d`) clears stale `7d` calibration.
    let mut downgraded = mk_codex_card("codex.g1", "chatgptfree", 0.0, now + Duration::days(1), now);
    downgraded.windows[0].label = "1d".into();
    downgraded.windows[0].duration_seconds = 86_400;
    assert!(tracker.record_known_resets_from_cards(&[downgraded]));
    assert!(
        tracker
            .estimate_for("codex.g1", None, "7d", 604_800, Some(locked))
            .is_none()
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn codex_graduation_pace_and_stabilizer_chaos_invariants() {
    let root = temp_dir("pace");
    let paths = AppPaths::for_data_dir(root.clone());
    let now = Utc::now();
    let reset_7d = now + Duration::days(7) - Duration::hours(8);

    // 1) Clean 8h Codex trajectory vs trajectory polluted with 1-poll & 2-poll downward dips AND upward spikes.
    let mut clean = Vec::new();
    for m in (0..=480).step_by(10) {
        let t = now - Duration::minutes(480 - m);
        let used = if m <= 420 {
            (m as f64 / 420.0) * 39.0
        } else {
            39.0 + ((m - 420) as f64 / 60.0) * 13.0
        };
        clean.push(QuotaRateSample {
            captured_at: t,
            used_percent: used.round(),
            resets_at: Some(reset_7d),
        });
    }
    let mut polluted = clean.clone();
    // Inject downward 1-poll dip, downward 2-poll consecutive dip, and upward 1-poll spike.
    let p_dn1 = polluted.iter().position(|s| (now - s.captured_at).num_minutes() <= 50).unwrap();
    let t_dn1 = polluted[p_dn1].captured_at;
    polluted.insert(
        p_dn1,
        QuotaRateSample {
            captured_at: t_dn1 - Duration::minutes(1),
            used_percent: 8.0,
            resets_at: Some(reset_7d),
        },
    );
    let p_dn2 = polluted.iter().position(|s| (now - s.captured_at).num_minutes() <= 30).unwrap();
    let t_dn2 = polluted[p_dn2].captured_at;
    polluted.insert(
        p_dn2,
        QuotaRateSample {
            captured_at: t_dn2 - Duration::minutes(3),
            used_percent: 0.0,
            resets_at: Some(reset_7d),
        },
    );
    polluted.insert(
        p_dn2 + 1,
        QuotaRateSample {
            captured_at: t_dn2 - Duration::minutes(1),
            used_percent: 0.0,
            resets_at: Some(reset_7d),
        },
    );
    let p_up = polluted.iter().position(|s| (now - s.captured_at).num_minutes() <= 15).unwrap();
    let t_up = polluted[p_up].captured_at;
    polluted.insert(
        p_up,
        QuotaRateSample {
            captured_at: t_up - Duration::minutes(1),
            used_percent: 96.0,
            resets_at: Some(reset_7d),
        },
    );

    let w7 = mk_win("7d", Some(52.0), Some(reset_7d), 604_800);
    let pace_clean = compute_pace_info_observed(&w7, &clean, &[], Some(now), now).unwrap();
    let pace_polluted = compute_pace_info_observed(&w7, &polluted, &[], Some(now), now).unwrap();
    let h_clean = pace_clean.hours_to_empty.unwrap();
    let h_polluted = pace_polluted.hours_to_empty.unwrap();
    assert!(
        (h_clean - h_polluted).abs() < 0.35,
        "glitches distorted CT-EWLS ETA: clean={h_clean:.2}h polluted={h_polluted:.2}h"
    );

    // 2) Persisted QuotaRateHistory self-heals BOTH downward dips AND upward spikes on load.
    let mut rh = QuotaRateHistory::default();
    rh.series.insert("codex.g1\x007d".into(), polluted);
    rh.save(&paths);
    let reloaded = QuotaRateHistory::load(&paths);
    let healed = reloaded.samples_for("codex.g1", "7d");
    assert!(
        healed
            .iter()
            .filter(|s| (now - s.captured_at).num_minutes() <= 60)
            .all(|s| (35.0..=60.0).contains(&s.used_percent)),
        "rate history failed to self-heal dips and spikes on load"
    );

    // 3) Stabilizer blocks cold-start downward dips (2 polls) AND backward `resets_at` replica jumps
    //    (2 polls), while accepting forward cycle rollovers immediately and 3-poll real refills.
    let mut stab = QuotaSnapshotStabilizer::default();
    let mut cached = HashMap::new();
    cached.insert(
        "codex.s1".into(),
        mk_codex_card("codex.s1", "pro", 52.0, reset_7d, now - Duration::minutes(2)),
    );
    stab.seed_from_cached(&cached, now);

    // 2-poll stale backward resets_at regression (older cycle still in past/earlier by 7d): HELD!
    let older_reset = reset_7d - Duration::days(7);
    for k in 1..=2 {
        let mut back = vec![mk_codex_card(
            "codex.s1",
            "pro",
            99.0,
            older_reset,
            now + Duration::minutes(k),
        )];
        stab.stabilize(&mut back, now + Duration::minutes(k));
        assert_eq!(back[0].windows[0].used_percent, Some(52.0));
        assert_eq!(back[0].windows[0].resets_at, Some(reset_7d));
    }

    // 2-poll same-cycle downward regression (52% -> 0% -> 0%): HELD!
    for k in 3..=4 {
        let mut dip = vec![mk_codex_card(
            "codex.s1",
            "pro",
            0.0,
            reset_7d,
            now + Duration::minutes(k),
        )];
        stab.stabilize(&mut dip, now + Duration::minutes(k));
        assert_eq!(dip[0].windows[0].used_percent, Some(52.0));
    }

    // Genuine 3-poll same-cycle refill confirms on poll #3.
    for (k, val) in [(5, 10.0), (6, 10.0), (7, 11.0)] {
        let mut refill = vec![mk_codex_card(
            "codex.s1",
            "pro",
            val,
            reset_7d,
            now + Duration::minutes(k),
        )];
        stab.stabilize(&mut refill, now + Duration::minutes(k));
        assert_eq!(
            refill[0].windows[0].used_percent,
            Some(if k < 7 { 52.0 } else { 11.0 })
        );
    }

    // Forward cycle rollover (+7d) passes through immediately on poll #1.
    let next_reset = reset_7d + Duration::days(7);
    let mut rolled = vec![mk_codex_card(
        "codex.s1",
        "pro",
        0.0,
        next_reset,
        now + Duration::minutes(8),
    )];
    stab.stabilize(&mut rolled, now + Duration::minutes(8));
    assert_eq!(rolled[0].windows[0].used_percent, Some(0.0));
    assert_eq!(rolled[0].windows[0].resets_at, Some(next_reset));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn codex_graduation_plan_alias_normalization_and_reset_history_invariance() {
    for (raw, expected) in [
        ("pro", Some("pro")),
        ("chatgptpro", Some("pro")),
        ("ChatGPT_Pro", Some("pro")),
        ("chatgpt-pro", Some("pro")),
        ("chatgpt pro", Some("pro")),
        ("chatgptplus", Some("plus")),
        ("chatgptfree", Some("free")),
        ("chatgptteam", Some("team")),
        ("prolite", Some("prolite")),
        ("   ", None),
    ] {
        assert_eq!(
            normalize_codex_plan(Some(raw)).as_deref(),
            expected,
            "raw={raw}"
        );
    }

    let now = Utc::now();
    let r1 = now - Duration::minutes(30);
    let r2 = r1 + Duration::days(7);
    let mut hist = Map::new();

    // Cycle 1 recorded under `"chatgptpro"` before `r1`, Cycle 2 rolls over under `"pro"` after `r1`:
    // `previousReset` ("上轮剩余") MUST be captured and preserved across alias forms!
    let c1 = mk_codex_card("codex.rh1", "chatgptpro", 88.0, r1, now - Duration::hours(2));
    update_codex_reset_history(&mut hist, &[c1], now - Duration::hours(2));
    let c2 = mk_codex_card("codex.rh1", "pro", 5.0, r2, now);
    update_codex_reset_history(&mut hist, &[c2], now);

    let ticks = window_duration_ticks("7d", 604_800);
    let prev = lookup_previous_reset(&hist, "codex.rh1", "7d", ticks)
        .expect("previousReset must survive chatgptpro -> pro alias normalization");
    assert!((prev.remaining_percent - 12.0).abs() < 0.01);
}
