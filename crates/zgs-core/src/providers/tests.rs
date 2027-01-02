use super::*;
use chrono::Duration as ChronoDuration;
use serde_json::Map;

use crate::paths::codex_account_selector;

#[test]
fn subscription_metadata_retains_zero_and_never_treats_a_reset_as_expiry() {
    let until="2027-02-16T07:00:00Z";
    let usage=serde_json::json!({"rate_limit_status":{"credits":{"balance":"0","has_credits":false}},
        "subscriptionActiveUntil":until});
    let (_,_,_,credits,expires)=parse_codex_usage_payload(&usage,None);
    assert_eq!(credits, Some(0.));
    assert_eq!(expires,parse_ts(usage.get("subscriptionActiveUntil")));
    let mut old=serde_json::json!({"key":"c","provider":1,"label":"Codex",
        "credits":{"balance":0,"unlimited":true},"subscription":{"end":until,"kind":"active-until"}});
    old["resetCards"]=serde_json::json!({"count":0,"applicableCount":0});
    let card=parse_cached_card(&old).unwrap();
    assert_eq!(card.reset_cards.as_ref().unwrap().available_count,0);
    assert!(card.benefits.credits_unlimited);
    assert_eq!(card.credits_balance,Some(0.));
    assert_eq!(card.subscription_active_until,expires);
    let stored = serde_json::to_value(&card).unwrap();
    assert_eq!(parse_cached_card(&stored).unwrap().benefits,card.benefits);
    old["subscription"]["kind"]=serde_json::json!("billing");
    let period=parse_cached_card(&old).unwrap();
    assert_eq!(period.subscription_active_until,None);
    assert_eq!(period.benefits.billing_end,expires);
    old["subscription"]["kind"]=serde_json::json!("quota-reset");
    let reset=parse_cached_card(&old).unwrap();
    assert_eq!(reset.subscription_active_until,None);
    assert_eq!(reset.benefits.billing_end,None);
    assert_eq!(subscription_until(&serde_json::json!({"expiresAt":until,"resetsAt":until})),None);
}

#[test]
fn dock_item_id_matches_legacy_cockpit_grok_hash() {
    let card = QuotaCard {
        key: "cockpit:grok:c370b187-aa24-4e6d-9a31-a32992e75d82".into(),
        provider: "grok".into(),
        label: "Grok".into(),
        badge: None,
        accent: "#94c5ff".into(),
        active: true,
        account_hint: None,
        selector: None,
        identity_hash: None,
        source: "cockpit-cache".into(),
        windows: Vec::new(),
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
    };
    assert_eq!(
        card.dock_item_id(),
        "zgstokenbar.provider.grok-local:account:1751cf90c6faf7bf"
    );

    // Verify AGY groups[].buckets[] parser & Grok credits parser
    let agy_json = serde_json::json!({
        "command": {
            "data": {
                "groups": [{
                    "displayName": "Argon",
                    "buckets": [
                        { "window": "5h", "remaining_fraction": 0.72 },
                        { "window": "7d", "remaining_fraction": 0.88 }
                    ]
                }]
            }
        }
    });
    let agy_wins = parse_agy_usage_windows(&agy_json);
    assert_eq!(agy_wins.len(), 2);
    assert_eq!(agy_wins[0].label, "Argon · 5h");
    assert!((agy_wins[0].remaining_percent().unwrap() - 72.0).abs() < 0.01);

    let grok_json = serde_json::json!({
        "result": {
            "creditUsagePercent": 38.5,
            "prepaidBalance": 24.5,
            "currentPeriod": { "end": "2026-12-31T00:00:00Z" }
        }
    });
    let grok_card =
        parse_grok_billing_card(&grok_json, Some("u@example.com".into()), Some("SuperGrok".into()), Utc::now())
            .unwrap();
    assert_eq!(grok_card.badge.as_deref(), Some("SuperGrok"));
    assert!((grok_card.windows[0].used_percent.unwrap() - 38.5).abs() < 0.01);
    assert_eq!(grok_card.balance_text.as_deref(), Some("$24.50"));
}

#[test]
fn antigravity_primary_group_and_pace_hint() {
    let now = Utc::now();
    let card = QuotaCard {
        key: "cockpit:antigravity:a1".into(),
        provider: "antigravity".into(),
        label: "AGY".into(),
        badge: Some("Google AI Ultra".into()),
        accent: "#739df5".into(),
        active: true,
        account_hint: None,
        selector: None,
        identity_hash: None,
        source: "cockpit-cache".into(),
        windows: vec![
            QuotaWindow {
                label: "Gemini Pro".into(),
                used_percent: Some(20.0),
                resets_at: Some(now + ChronoDuration::hours(3)),
                duration_seconds: 18_000,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
            QuotaWindow {
                label: "Claude / GPT".into(),
                used_percent: Some(70.0),
                resets_at: Some(now + ChronoDuration::hours(3)),
                duration_seconds: 18_000,
                unlimited: false,
                previous_reset: None,
                pace_hint: None,
                pace: None,
                token_estimate: None,
            },
        ],
        balance_text: None,
        credits_balance: None,
        subscription_active_until: None,
        benefits: Default::default(),
        reset_cards: None,
        account_today_tokens: None,
        account_today_date: None,
        account_today_source: None,
        account_lifetime_tokens: None,
        captured_at: Some(now),
        attempted_at: Some(now),
        error: None,
    };
    assert_eq!(card.primary_remaining_for("smart", "Gemini Models"), Some(80.0));
    assert_eq!(card.primary_remaining_for("smart", "Claude/GPT"), Some(30.0));
    // Secondary for Gemini Models must NEVER leak Claude/GPT windows!
    let (p, s) = card.select_primary_and_secondary("7d", "Gemini Models");
    assert_eq!(p.unwrap().label, "Gemini Pro");
    assert!(s.is_none(), "Claude/GPT leaked as secondary: {:?}", s);
    let hint_ok = compute_pace_hint(&card.windows[0], now).unwrap();
    assert!(hint_ok.contains("重置时余"), "unexpected hint: {hint_ok}");
    let hint_deplete = compute_pace_hint(&card.windows[1], now).unwrap();
    assert!(hint_deplete.contains("耗尽"), "unexpected hint: {hint_deplete}");
}

#[test]
fn cockpit_expired_5h_window_resets_to_100_instead_of_vanishing() {
    let now = Utc::now();
    let saved = accounts::CockpitSavedAccounts {
        synced_at: now,
        platforms: vec![accounts::CockpitSavedPlatform {
            id: "antigravity".into(),
            accounts: vec![accounts::CockpitSavedAccount {
                id: "agy-test-1".into(),
                label: "u***r@gmail.com".into(),
                identity_hash: None,
                name_hash: None,
                plan: Some("Google AI Ultra".into()),
                subscription_active_until: Some(now+ChronoDuration::days(16)),
                quota_status: "available".into(),
                sampled_at: Some(now - ChronoDuration::hours(2)),
                windows: vec![
                    accounts::CockpitSavedWindow {
                        id: "Gemini · 7d".into(),
                        label: "Gemini · 7d".into(),
                        used_percent: Some(8.0),
                        resets_at: Some(now + ChronoDuration::days(3)),
                        unlimited: false,
                        duration_seconds: 0,
                    },
                    accounts::CockpitSavedWindow {
                        id: "Gemini · 5h".into(),
                        label: "Gemini · 5h".into(),
                        used_percent: Some(31.0),
                        resets_at: Some(now - ChronoDuration::minutes(30)),
                        unlimited: false,
                        duration_seconds: 0,
                    },
                ],
            }],
        }],
    };
    let mut cards = Vec::new();
    merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].subscription_active_until,Some(now+ChronoDuration::days(16)));
    let (p, s) = cards[0].select_primary_and_secondary("7d", "Gemini Models");
    assert_eq!(p.unwrap().label, "Gemini · 7d");
    assert_eq!(p.unwrap().remaining_percent(), Some(92.0));
    assert_eq!(s.unwrap().label, "Gemini · 5h");
    assert_eq!(s.unwrap().remaining_percent(), Some(100.0));
}

#[test]
fn cockpit_legacy_per_model_agy_and_copilot_infer_durations_and_pace() {
    let now = Utc::now();
    let saved = accounts::CockpitSavedAccounts {
        synced_at: now,
        platforms: vec![
            accounts::CockpitSavedPlatform {
                id: "antigravity".into(),
                accounts: vec![accounts::CockpitSavedAccount {
                    id: "agy-model-only".into(),
                    label: "u***@example.com".into(),
                    identity_hash: None,
                    name_hash: None,
                    plan: Some("g1-ultra-tier".into()),
                    subscription_active_until: None,
                    quota_status: "available".into(),
                    sampled_at: Some(now - ChronoDuration::minutes(2)),
                    windows: vec![accounts::CockpitSavedWindow {
                        id: "Gemini Neon (XHigh)".into(),
                        label: "Gemini Neon (XHigh)".into(),
                        used_percent: Some(90.0),
                        resets_at: Some(now + ChronoDuration::hours(2)),
                        unlimited: false,
                        duration_seconds: 0,
                    }],
                }],
            },
            accounts::CockpitSavedPlatform {
                id: "github-copilot".into(),
                accounts: vec![accounts::CockpitSavedAccount {
                    id: "gh-1".into(),
                    label: "dev".into(),
                    identity_hash: None,
                    name_hash: None,
                    plan: Some("pro".into()),
                    subscription_active_until: None,
                    quota_status: "available".into(),
                    sampled_at: Some(now - ChronoDuration::minutes(2)),
                    windows: vec![accounts::CockpitSavedWindow {
                        id: "chat".into(),
                        label: "chat".into(),
                        used_percent: Some(60.0),
                        resets_at: Some(now + ChronoDuration::days(20)),
                        unlimited: false,
                        duration_seconds: 0,
                    }],
                }],
            },
        ],
    };
    let mut cards = Vec::new();
    merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);
    enrich_cards_with_map(&mut cards, &Map::new(), None, None, None, now);

    let agy = cards.iter().find(|c| c.provider == "antigravity").unwrap();
    assert_eq!(agy.windows[0].duration_seconds, 18_000);
    let agy_pace = agy.windows[0].pace.as_ref().expect("AGY pace computed");
    assert_eq!(agy_pace.status, "warning");
    assert!(agy_pace.label_zh.contains("耗尽"));

    let copilot = cards.iter().find(|c| c.provider == "copilot").unwrap();
    assert_eq!(copilot.windows[0].duration_seconds, 30 * 86_400);
    let cp_pace = copilot.windows[0].pace.as_ref().expect("Copilot pace computed");
    assert_eq!(cp_pace.status, "warning");
    assert!(cp_pace.label_zh.contains("耗尽"));
}

#[test]
fn jwt_expiry_and_cockpit_codex_snapshot_fallback() {
    use base64::Engine as _;
    let mk_jwt = |exp: i64| {
        let hdr = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let pay = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"exp":{exp}}}"#));
        format!("{hdr}.{pay}.sig")
    };
    let old_tok = mk_jwt(1_700_000_000);
    let new_tok = mk_jwt(1_800_000_000);
    assert_eq!(jwt_expiry(&old_tok).unwrap().timestamp(), 1_700_000_000);
    assert!(is_token_fresher(&new_tok, &old_tok));
    assert!(!is_token_fresher(&old_tok, &new_tok));

    let now = Utc::now();
    let cred = CodexCred {
        key: "codex:acc-1".into(),
        selector: "acc-1".into(),
        source: "cockpit".into(),
        active: false,
        imported: true,
        cockpit_linked: true,
        auth_file: None,
        access_token: old_tok,
        refresh_token: Some("rt-old".into()),
        client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
        account_id: Some("acc-1".into()),
        email: Some("dev@example.com".into()),
        plan: Some("pro".into()),
        cockpit_snapshot: Some(accounts::CockpitCodexSnapshot {
            account_id: "acc-1".into(),
            email: Some("dev@example.com".into()),
            plan: Some("pro".into()),
            access_token: String::new(),
            refresh_token: String::new(),
            usage_updated_at: Some(now - ChronoDuration::hours(2)),
            raw_quota_data: Some(serde_json::json!({
                "account_id": "acc-1",
                "plan_type": "pro",
                "rate_limit": {
                    "primary_window": {
                        "limit_window_seconds": 18000,
                        "used_percent": 45.0,
                        "reset_at": (now - ChronoDuration::minutes(10)).timestamp()
                    },
                    "secondary_window": {
                        "limit_window_seconds": 604800,
                        "used_percent": 22.0,
                        "reset_at": (now + ChronoDuration::days(4)).timestamp()
                    }
                }
            })),
            reset_credits_available: Some(2),
            reset_credits_next_expiry: Some(now + ChronoDuration::days(10)),
        }),
    };
    let card = build_codex_card_from_cockpit_snapshot(&cred, now)
        .expect("valid Cockpit snapshot builds card");
    assert_eq!(card.source, "cockpit-snapshot");
    assert_eq!(card.windows.len(), 2);
    // Expired 5h window resets cleanly to 0% used (100% remaining); active 7d stays 22% used
    assert_eq!(card.windows[0].label, "5h");
    assert_eq!(card.windows[0].used_percent, Some(0.0));
    assert_eq!(card.windows[1].label, "7d");
    assert_eq!(card.windows[1].used_percent, Some(22.0));
    assert_eq!(card.reset_cards.as_ref().unwrap().available_count, 2);

    // CAS guard on local auth.json rotation refuses stale overwrite
    let tmp = std::env::temp_dir().join(format!("zgs-cas-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).unwrap();
    let auth_p = tmp.join("auth.json");
    std::fs::write(
        &auth_p,
        r#"{"tokens":{"access_token":"cur-acc","refresh_token":"cur-ref"}}"#,
    )
    .unwrap();
    assert!(!persist_local_codex_auth_rotation(
        &auth_p,
        "stale-acc",
        "cur-ref",
        "next-acc",
        Some("next-ref"),
        None
    ));
    assert!(persist_local_codex_auth_rotation(
        &auth_p,
        "cur-acc",
        "cur-ref",
        "next-acc",
        Some("next-ref"),
        None
    ));
    let updated: Value =
        serde_json::from_str(&std::fs::read_to_string(&auth_p).unwrap()).unwrap();
    assert_eq!(updated["tokens"]["access_token"], "next-acc");
    assert_eq!(updated["tokens"]["refresh_token"], "next-ref");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn proxy_normalization_and_codex_profile_stats_parsing() {
    assert_eq!(normalize_proxy_url("127.0.0.1:7897").as_deref(), Some("http://127.0.0.1:7897"));
    assert_eq!(
        normalize_proxy_url("http://127.0.0.1:7897").as_deref(),
        Some("http://127.0.0.1:7897")
    );
    assert_eq!(normalize_proxy_url("socks5://127.0.0.1:7897"), None);
    assert_eq!(
        parse_windows_proxy_server("127.0.0.1:7897"),
        ParsedProxyConfig {
            all: Some("http://127.0.0.1:7897".into()),
            http: None,
            https: None,
        }
    );
    assert_eq!(
        parse_windows_proxy_server("http=127.0.0.1:7897;https=127.0.0.1:7898;socks=127.0.0.1:7899"),
        ParsedProxyConfig {
            all: None,
            http: Some("http://127.0.0.1:7897".into()),
            https: Some("http://127.0.0.1:7898".into()),
        }
    );
    let merged = merge_no_proxy_csv(&[Some("<local>;10.*".into()), Some("localhost,192.168.*".into())]);
    assert!(merged.contains("127.0.0.1"));
    assert!(merged.contains("10.*"));
    assert!(merged.contains("192.168.*"));
    assert!(merged.contains("<local>"));
    assert!(host_matches_no_proxy("intranet", &merged));
    assert!(!host_matches_no_proxy("imap.gmail.com", &merged));

    let payload = serde_json::json!({
        "stats": {
            "lifetime_tokens": 240_877_318_724_i64,
            "daily_usage_buckets": [
                { "start_date": "2026-12-25", "tokens": 108_395_186_i64 },
                { "start_date": "2026-12-26", "tokens": 831_150_053_i64 }
            ]
        }
    });
    let parsed = parse_codex_profile_stats(&payload).unwrap();
    assert_eq!(parsed.lifetime_tokens, 240_877_318_724);

    // Negative lifetime_tokens rejected.
    let invalid = serde_json::json!({"stats": {"lifetime_tokens": -1}});
    assert!(parse_codex_profile_stats(&invalid).is_none());

    // Legacy PT/UTC cached `accountTodayTokens` without `local-jsonl` source is ignored.
    let now = Utc::now();
    let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let mut legacy_card = parse_cached_card(&serde_json::json!({
        "key": "codex.legacy",
        "provider": "codex",
        "label": "Codex",
        "accountTodayTokens": 831_150_053_i64,
        "accountTodayDate": today_local,
        "windows": []
    }))
    .unwrap();
    assert_eq!(legacy_card.account_today_tokens_for(now), None);
    legacy_card.account_today_source = Some(quota_calibration::ACCOUNT_TODAY_SOURCE_LOCAL_JSONL.into());
    assert_eq!(legacy_card.account_today_tokens_for(now), Some(831_150_053));
}

#[test]
fn refresh_codex_local_telemetry_preserves_fresher_disk_quota_cache() {
    let root = std::env::temp_dir().join(format!("zgs-local-race-{}", uuid::Uuid::new_v4().simple()));
    let home = root.join("codex-home");
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let data_dir = root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let paths = AppPaths {
        data_dir: data_dir.clone(),
        isolated_data_root: true,
        cockpit_dir: root.join("cockpit"),
        codex_home: home.clone(),
        agy_dir: root.join("agy"),
        cockpit_agy_root: root.join("cockpit-agy"),
        claude_dir: root.join("claude"),
        grok_dir: root.join("grok"),
        bridge_registry: root.join("bridge").join("instances.json"),
    };

    fs::write(
        home.join("auth.json"),
        r#"{"tokens":{"access_token":"tok","account_id":"acct-race"}}"#,
    )
    .unwrap();
    let sel = codex_account_selector("acct-race");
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
    let reset_old = now + ChronoDuration::days(4);
    let reset_fresh = now + ChronoDuration::days(6);

    // Local JSONL has today's tokens under the FRESH reset (R2).
    let line = serde_json::json!({
        "timestamp": today_noon.to_rfc3339(),
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "total_token_usage": { "total_tokens": 120_000_000, "input_tokens": 100_000_000, "cached_input_tokens": 80_000_000 },
                "last_token_usage": { "input_tokens": 100_000 }
            },
            "rate_limits": {
                "limit_id": "codex",
                "plan_type": "pro",
                "primary": { "used_percent": 18.0, "window_minutes": 10080, "resets_at": reset_fresh.timestamp() }
            }
        }
    })
    .to_string();
    fs::write(sessions.join("rollout-race.jsonl"), line + "\n").unwrap();

    // Disk `quota-cache.json` was JUST updated by a concurrent `refresh_all` with fresher Codex (18%, R2)
    // AND fresher Claude (12% used).
    let fresh_disk = serde_json::json!({
        "cards": [
            {
                "key": sel,
                "provider": "codex",
                "label": "Codex",
                "badge": "pro",
                "accent": "#45bfa3",
                "active": true,
                "selector": sel,
                "source": "local",
                "windows": [{ "label": "7d", "usedPercent": 18.0, "resetsAt": reset_fresh, "durationSeconds": 604800 }],
                "capturedAt": now
            },
            {
                "key": "claude.account",
                "provider": "claude",
                "label": "Claude",
                "badge": "Max",
                "accent": "#e29578",
                "active": true,
                "source": "oauth",
                "windows": [{ "label": "5h", "usedPercent": 12.0, "resetsAt": reset_fresh, "durationSeconds": 18000 }],
                "capturedAt": now
            }
        ],
        "capturedAt": now,
        "codexResetHistory": {}
    });
    fs::write(paths.quota_cache_path(), serde_json::to_vec(&fresh_disk).unwrap()).unwrap();

    // Caller passes a STALE pre-`refresh_all` snapshot (Codex 10% R1, Claude 5%).
    let mut stale_cards = vec![
        QuotaCard {
            key: sel.clone(),
            provider: "codex".into(),
            label: "Codex".into(),
            badge: Some("pro".into()),
            accent: "#45bfa3".into(),
            active: true,
            account_hint: None,
            selector: Some(sel.clone()),
            identity_hash: None,
            source: "local".into(),
            windows: vec![QuotaWindow {
                label: "7d".into(),
                used_percent: Some(10.0),
                resets_at: Some(reset_old),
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
            captured_at: Some(now - ChronoDuration::seconds(60)),
            attempted_at: None,
            error: None,
        },
        QuotaCard {
            key: "claude.account".into(),
            provider: "claude".into(),
            label: "Claude".into(),
            badge: Some("Max".into()),
            accent: "#e29578".into(),
            active: true,
            account_hint: None,
            selector: None,
            identity_hash: None,
            source: "oauth".into(),
            windows: vec![QuotaWindow {
                label: "5h".into(),
                used_percent: Some(5.0),
                resets_at: Some(reset_old),
                duration_seconds: 18_000,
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
            captured_at: Some(now - ChronoDuration::seconds(60)),
            attempted_at: None,
            error: None,
        },
    ];

    assert!(refresh_codex_local_telemetry(&paths, &mut stale_cards, now));

    // On-disk `quota-cache.json` MUST preserve fresher HTTP readings across ALL providers
    // while cleanly patching Codex `accountTodayTokens`!
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(paths.quota_cache_path()).unwrap()).unwrap();
    let saved_cards = saved["cards"].as_array().unwrap();
    assert_eq!(saved_cards.len(), 2);
    assert_eq!(saved_cards[0]["windows"][0]["usedPercent"].as_f64(), Some(18.0));
    assert_eq!(saved_cards[0]["accountTodayTokens"].as_i64(), Some(120_000_000));
    assert_eq!(saved_cards[0]["accountTodaySource"].as_str(), Some("local-jsonl"));
    assert_eq!(saved_cards[1]["windows"][0]["usedPercent"].as_f64(), Some(12.0));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn merge_cockpit_cards_retains_7d_windows_clears_available_error_and_merges_agy_local() {
    let now = Utc::now();
    let sampled_40h_ago = now - ChronoDuration::hours(40);
    let sampled_10d_ago = now - ChronoDuration::days(10);
    let future_7d_reset = now + ChronoDuration::days(3);
    let expired_5h_reset = now - ChronoDuration::hours(35);

    let local_hash = hash_usage_identity(Some("ultra1@example.com")).unwrap();
    let second_hash = hash_usage_identity(Some("ultra2@example.com")).unwrap();
    let stale_hash = hash_usage_identity(Some("stale@example.com")).unwrap();
    let sub_until = now + ChronoDuration::days(20);

    // Start with:
    // 1) `antigravity.local` from `agy -p /usage` (has live windows + email hash, missing badge/sub_until)
    // 2) A previously persisted broken `source: "cockpit-cache"` ghost from old `quota-cache.json` (`err = "available"`, 0 windows)
    let mut cards = vec![
        QuotaCard {
            key: "antigravity.local".into(),
            provider: "antigravity".into(),
            label: "Antigravity".into(),
            badge: None,
            accent: "#739df5".into(),
            active: true,
            account_hint: None,
            selector: None,
            identity_hash: Some(local_hash.clone()),
            source: "agy-cli".into(),
            windows: vec![QuotaWindow {
                label: "Gemini · 7d".into(),
                used_percent: Some(12.0),
                resets_at: Some(future_7d_reset),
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
            captured_at: Some(now),
            attempted_at: Some(now),
            error: None,
        },
        QuotaCard {
            key: "cockpit:antigravity:u2".into(),
            provider: "antigravity".into(),
            label: "u***2@example.com".into(),
            badge: Some("g1-ultra-tier".into()),
            accent: "#739df5".into(),
            active: false,
            account_hint: Some("u***2@example.com".into()),
            selector: None,
            identity_hash: Some(second_hash.clone()),
            source: "cockpit-cache".into(),
            windows: Vec::new(),
            balance_text: None,
            credits_balance: None,
            subscription_active_until: None,
            benefits: Default::default(),
            reset_cards: None,
            account_today_tokens: None,
            account_today_date: None,
            account_today_source: None,
            account_lifetime_tokens: None,
            captured_at: Some(sampled_40h_ago),
            attempted_at: Some(sampled_40h_ago),
            error: Some("available".into()),
        },
    ];

    let mk_saved_acc = |id: &str, lbl: &str, hash: &str, sampled: DateTime<Utc>| {
        accounts::CockpitSavedAccount {
            id: id.into(),
            label: lbl.into(),
            identity_hash: Some(hash.into()),
            name_hash: None,
            plan: Some("g1-ultra-tier".into()),
            subscription_active_until: Some(sub_until),
            quota_status: "available".into(),
            sampled_at: Some(sampled),
            windows: vec![
                accounts::CockpitSavedWindow {
                    id: "Gemini · 7d".into(),
                    label: "Gemini · 7d".into(),
                    used_percent: Some(25.0),
                    resets_at: Some(future_7d_reset),
                    unlimited: false,
                    duration_seconds: 604_800,
                },
                accounts::CockpitSavedWindow {
                    id: "Gemini · 5h".into(),
                    label: "Gemini · 5h".into(),
                    used_percent: Some(94.0),
                    resets_at: Some(expired_5h_reset),
                    unlimited: false,
                    duration_seconds: 18_000,
                },
            ],
        }
    };

    // Include duplicate `antigravity` + `antigravity_ide` platforms to verify deduplication.
    let saved = accounts::CockpitSavedAccounts {
        synced_at: sampled_40h_ago,
        platforms: vec![
            accounts::CockpitSavedPlatform {
                id: "antigravity".into(),
                accounts: vec![
                    mk_saved_acc("u1", "u***1@example.com", &local_hash, sampled_40h_ago),
                    mk_saved_acc("u2", "u***2@example.com", &second_hash, sampled_40h_ago),
                    mk_saved_acc("u3", "s***e@example.com", &stale_hash, sampled_10d_ago),
                ],
            },
            accounts::CockpitSavedPlatform {
                id: "antigravity_ide".into(),
                accounts: vec![
                    mk_saved_acc("u1_alias", "u***1@example.com", &local_hash, sampled_40h_ago),
                    mk_saved_acc("u2_alias", "u***2@example.com", &second_hash, sampled_40h_ago),
                ],
            },
        ],
    };

    merge_cockpit_cards(&mut cards, Some(&saved), &HashSet::new(), now);

    // Exactly 3 cards: `antigravity.local` (merged with u1), `u2` (40h old -> valid!), `u3` (10d old -> stale).
    assert_eq!(cards.len(), 3);

    let local = cards.iter().find(|c| c.key == "antigravity.local").unwrap();
    assert_eq!(local.badge.as_deref(), Some("g1-ultra-tier"));
    assert_eq!(local.account_hint.as_deref(), Some("u***1@example.com"));
    assert_eq!(local.subscription_active_until, Some(sub_until));
    assert_eq!(local.windows[0].used_percent, Some(12.0), "live agy-cli reading stays authoritative");

    let u2 = cards.iter().find(|c| c.key == "cockpit:antigravity:u2").unwrap();
    assert_eq!(u2.error, None, "40h snapshot within 7d must clear error and never report 'available'");
    assert_eq!(u2.windows.len(), 2);
    assert_eq!(u2.windows[0].used_percent, Some(25.0));
    assert_eq!(u2.windows[0].resets_at, Some(future_7d_reset));
    assert_eq!(u2.windows[1].used_percent, Some(0.0), "expired 5h window auto-resets to 0% used");
    assert_eq!(u2.windows[1].resets_at, None);

    let u3 = cards.iter().find(|c| c.key == "cockpit:antigravity:u3").unwrap();
    assert!(u3.windows.is_empty());
    assert_eq!(u3.error.as_deref(), Some("stale"), ">7d snapshot reports 'stale', never 'available'");

    // When a provider is managed directly by ZGSTokenBar's own vault (`vault_providers`),
    // `merge_cockpit_cards` must NOT inject legacy `cockpit-cache` entries for that provider.
    let mut vault_cards = Vec::new();
    let mut vault_provs = HashSet::new();
    vault_provs.insert("antigravity".to_string());
    merge_cockpit_cards(&mut vault_cards, Some(&saved), &vault_provs, now);
    assert!(vault_cards.is_empty(), "vault-managed provider must skip legacy cockpit-cache injection");
}

fn fixture_agy_token(tag: &str) -> String {
    format!("ya29.{tag}")
}

#[test]
fn agy_isolated_token_files_handle_unified_and_enterprise_and_cleanup_temp_dir() {
    let now = Utc::now();
    let mk_acc = |oauth_key: Option<&str>| accounts::ImportedProviderAccount {
        account_id: "antigravity.0123456789".into(),
        provider: "antigravity".into(),
        label: "a***@e***.test".into(),
        email: Some("alice@example.test".into()),
        login: None,
        plan: Some("ULTRA".into()),
        access_token: fixture_agy_token("test-access"),
        refresh_token: "1//test-refresh".into(),
        token_type: Some("Bearer".into()),
        expires_at: Some(now + chrono::Duration::hours(1)),
        oauth_client_key: oauth_key.map(String::from),
        token_endpoint: None,
        client_id: None,
        subscription_active_until: None,
        import_source: "cockpit".into(),
        imported_at: Some(now),
        verified_at: None,
        updated_at: Some(now),
    };

    let unified_dir = std::env::temp_dir().join(format!(
        "zgs-agy-tok-u-{}",
        uuid::Uuid::new_v4().simple()
    ));
    {
        let guard = TempDirGuard(unified_dir.clone());
        let tok_path = build_agy_isolated_token_files(&guard.0, &mk_acc(Some("antigravity_unified"))).unwrap();
        assert_eq!(
            tok_path.file_name().and_then(|n| n.to_str()),
            Some("antigravity-oauth-token-unified")
        );
        assert!(
            guard.0.join(".gemini/antigravity-cli/antigravity-oauth-token-unified-session").is_file(),
            "unified account must write unified session flag file"
        );
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&tok_path).unwrap()).unwrap();
        assert_eq!(parsed.get("unified").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(parsed.get("id_token_email").and_then(|v| v.as_str()), Some("alice@example.test"));
        assert_eq!(parsed.pointer("/token/access_token").and_then(|v| v.as_str()), Some("ya29.test-access"));
    }
    assert!(!unified_dir.exists(), "TempDirGuard must clean up isolated dir on drop");

    let ent_dir = std::env::temp_dir().join(format!(
        "zgs-agy-tok-e-{}",
        uuid::Uuid::new_v4().simple()
    ));
    {
        let guard = TempDirGuard(ent_dir.clone());
        let tok_path = build_agy_isolated_token_files(&guard.0, &mk_acc(Some("antigravity_enterprise"))).unwrap();
        assert_eq!(
            tok_path.file_name().and_then(|n| n.to_str()),
            Some("antigravity-oauth-token")
        );
        assert!(
            !guard.0.join(".gemini/antigravity-cli/antigravity-oauth-token-unified-session").exists(),
            "enterprise/legacy account must NOT write unified session flag file"
        );
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&tok_path).unwrap()).unwrap();
        assert!(parsed.get("unified").is_none());
        assert_eq!(parsed.pointer("/token/refresh_token").and_then(|v| v.as_str()), Some("1//test-refresh"));
    }
    assert!(!ent_dir.exists(), "TempDirGuard must clean up enterprise temp dir on drop");
}

#[tokio::test]
async fn agy_accounts_keep_stable_vault_key_across_transient_local_failure_and_recovery() {
    let now = Utc::now();
    let email1 = "ultra1@example.test";
    let email2 = "ultra2@example.test";
    let id1 = crate::paths::provider_account_selector("antigravity", email1);
    let id2 = crate::paths::provider_account_selector("antigravity", email2);
    let sub_until = now + ChronoDuration::days(15);

    let mk_vault = |id: &str, email: &str, plan: &str| accounts::ImportedProviderAccount {
        account_id: id.into(),
        provider: "antigravity".into(),
        label: mask_email(email),
        email: Some(email.into()),
        login: None,
        plan: Some(plan.into()),
        access_token: fixture_agy_token("test"),
        refresh_token: "1//test".into(),
        token_type: Some("Bearer".into()),
        expires_at: Some(now + ChronoDuration::hours(1)),
        oauth_client_key: Some("antigravity_unified".into()),
        token_endpoint: None,
        client_id: None,
        subscription_active_until: Some(sub_until),
        import_source: "cockpit".into(),
        imported_at: Some(now),
        verified_at: None,
        updated_at: Some(now),
    };
    let vault_accounts = vec![
        mk_vault(&id1, email1, "g1-ultra-tier"),
        mk_vault(&id2, email2, "g1-pro-tier"),
    ];
    let mk_win = move |used: f64| {
        vec![QuotaWindow {
            label: "Gemini · 7d".into(),
            used_percent: Some(used),
            resets_at: Some(now + ChronoDuration::days(3)),
            duration_seconds: 604_800,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        }]
    };
    let mk_vault_card = move |acc: accounts::ImportedProviderAccount, used: f64, at: DateTime<Utc>| {
        let mut c = QuotaCard::new_base(
            acc.account_id.clone(),
            "antigravity",
            acc.masked_label(),
            "#739df5",
            "agy-vault",
        );
        c.badge = acc.plan.clone();
        c.account_hint = Some(acc.masked_label());
        c.selector = Some(acc.account_id.clone());
        c.identity_hash = acc.identity_hash();
        c.windows = mk_win(used);
        c.captured_at = Some(at);
        c.attempted_at = Some(at);
        c
    };

    // Tick 1: `fetch_antigravity_local` fails transiently -> vault emits `id1` and `id2`.
    let (cards_t1, miss_t1) = fetch_antigravity_accounts_with(
        &vault_accounts,
        &HashMap::new(),
        &HashSet::new(),
        Some(email1),
        None,
        false,
        false,
        now,
        || async { None },
        move |acc| async move { mk_vault_card(acc, 18.0, now) },
    )
    .await;
    assert_eq!(miss_t1, Some(Some(now)));
    assert_eq!(cards_t1.len(), 2);
    assert!(cards_t1.iter().any(|c| c.key == id1 && c.source == "agy-vault"));
    assert!(cards_t1.iter().any(|c| c.key == id2 && c.source == "agy-vault"));

    // Tick 2 (16m later): `fetch_antigravity_local` recovers for `email1`.
    // The SAME account MUST keep key `id1` (never flip to `"antigravity.local"`),
    // retain `source = "agy-cli"` & `active = true`, supplement missing vault metadata,
    // and not emit a duplicate card for `email1`.
    let t2 = now + ChronoDuration::minutes(16);
    let prev_t2: HashMap<String, QuotaCard> =
        cards_t1.into_iter().map(|c| (c.key.clone(), c)).collect();
    let (cards_t2, miss_t2) = fetch_antigravity_accounts_with(
        &vault_accounts,
        &prev_t2,
        &HashSet::new(),
        Some(email1),
        miss_t1.flatten(),
        false,
        false,
        t2,
        || async move {
            let mut c = QuotaCard::new_base(
                "antigravity.local",
                "antigravity",
                "Antigravity",
                "#739df5",
                "agy-cli",
            );
            c.active = true;
            c.identity_hash = hash_usage_identity(Some(email1));
            c.windows = mk_win(24.0);
            c.captured_at = Some(t2);
            c.attempted_at = Some(t2);
            Some(c)
        },
        move |acc| async move { mk_vault_card(acc, 31.0, t2) },
    )
    .await;
    assert_eq!(miss_t2, Some(None), "local recovery clears miss cooldown");
    assert_eq!(cards_t2.len(), 2, "must not duplicate local+vault account");
    let recovered = cards_t2.iter().find(|c| c.key == id1).expect("key stays id1");
    assert_eq!(recovered.selector.as_deref(), Some(id1.as_str()));
    assert_eq!(recovered.source, "agy-cli");
    assert!(recovered.active);
    assert_eq!(recovered.badge.as_deref(), Some("g1-ultra-tier"));
    assert_eq!(recovered.subscription_active_until, Some(sub_until));
    assert_eq!(recovered.windows[0].used_percent, Some(24.0));
    assert!(
        cards_t2.iter().all(|c| c.key != "antigravity.local"),
        "vault-matched local account must never flip to antigravity.local"
    );

    // Tick 3 (2m later, non-forced): cooldown reuse finds `id1` directly without re-running local CLI!
    let t3 = t2 + ChronoDuration::minutes(2);
    let prev_t3: HashMap<String, QuotaCard> =
        cards_t2.into_iter().map(|c| (c.key.clone(), c)).collect();
    let local_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let local_called_c = local_called.clone();
    let (cards_t3, _) = fetch_antigravity_accounts_with(
        &vault_accounts,
        &prev_t3,
        &HashSet::new(),
        Some(email1),
        None,
        false,
        false,
        t3,
        move || async move {
            local_called_c.store(true, std::sync::atomic::Ordering::SeqCst);
            None
        },
        move |acc| async move { mk_vault_card(acc, 99.0, t3) },
    )
    .await;
    assert!(!local_called.load(std::sync::atomic::Ordering::SeqCst), "cooldown should reuse cached id1");
    assert_eq!(cards_t3.len(), 2);
    assert_eq!(cards_t3.iter().find(|c| c.key == id1).unwrap().windows[0].used_percent, Some(24.0));

    // Standalone non-vault local account keeps `"antigravity.local"` for 100% compatibility.
    let (solo_cards, _) = fetch_antigravity_accounts_with(
        &[],
        &HashMap::new(),
        &HashSet::new(),
        Some(email1),
        None,
        false,
        false,
        t3,
        || async move {
            let mut c = QuotaCard::new_base(
                "antigravity.local",
                "antigravity",
                "Antigravity",
                "#739df5",
                "agy-cli",
            );
            c.active = true;
            c.identity_hash = hash_usage_identity(Some(email1));
            c.windows = mk_win(10.0);
            c.captured_at = Some(t3);
            Some(c)
        },
        move |acc| async move { mk_vault_card(acc, 0.0, t3) },
    )
    .await;
    assert_eq!(solo_cards.len(), 1);
    assert_eq!(solo_cards[0].key, "antigravity.local");
}

#[test]
fn parse_agy_cli_json_and_grok_token_endpoint_guards_reject_malformed_inputs() {
    // Inverted braces must never panic!
    assert!(parse_agy_cli_json("} noisy output {").is_none());
    assert_eq!(
        parse_agy_cli_json("warning line\n{\"ok\":true}\ntrailer")
            .and_then(|v| v.get("ok").and_then(|x| x.as_bool())),
        Some(true)
    );

    assert!(is_allowed_grok_token_endpoint("https://auth.x.ai/oauth2/token"));
    assert!(is_allowed_grok_token_endpoint("https://x.ai/oauth2/token"));
    assert!(is_allowed_grok_token_endpoint("https://accounts.grok.com/oauth2/token"));
    assert!(!is_allowed_grok_token_endpoint("http://auth.x.ai/oauth2/token"));
    assert!(!is_allowed_grok_token_endpoint("https://evil.example/oauth2/token"));
    assert!(!is_allowed_grok_token_endpoint("https://notx.ai/oauth2/token"));
    assert!(!is_allowed_grok_token_endpoint("https://user:pass@auth.x.ai/oauth2/token"));
}

#[tokio::test]
async fn antigravity_cooldown_cache_bypasses_once_consumed_window_passes_reset() {
    let now = Utc::now();
    let email = "reset-due@example.com";
    let id = crate::paths::provider_account_selector("antigravity", email);
    let vault_acc = accounts::ImportedProviderAccount {
        provider: "antigravity".into(),
        account_id: id.clone(),
        label: mask_email(email),
        email: Some(email.into()),
        login: None,
        plan: Some("g1-ultra-tier".into()),
        access_token: fixture_agy_token("test"),
        refresh_token: "1//test".into(),
        token_type: Some("Bearer".into()),
        expires_at: Some(now + ChronoDuration::hours(1)),
        oauth_client_key: Some("antigravity_unified".into()),
        token_endpoint: None,
        client_id: None,
        subscription_active_until: None,
        import_source: "cockpit".into(),
        imported_at: Some(now),
        verified_at: None,
        updated_at: Some(now),
    };
    let mut cached = QuotaCard::new_base(id.clone(), "antigravity", "r***e@example.com", "#739df5", "agy-vault");
    cached.identity_hash = vault_acc.identity_hash();
    cached.captured_at = Some(now - ChronoDuration::minutes(2));
    cached.windows = vec![QuotaWindow {
        label: "Claude and GPT models · 7d".into(),
        used_percent: Some(100.0),
        resets_at: Some(now - ChronoDuration::seconds(30)),
        duration_seconds: 604_800,
        unlimited: false,
        previous_reset: None,
        pace_hint: Some("已耗尽 · 等待重置".into()),
        pace: None,
        token_estimate: None,
    }];
    let mut prev_cards = HashMap::new();
    prev_cards.insert(id.clone(), cached);

    let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fetches_c = fetches.clone();
    let (cards, _) = fetch_antigravity_accounts_with(
        &[vault_acc],
        &prev_cards,
        &HashSet::new(),
        None,
        Some(now),
        false,
        false,
        now,
        || async { None },
        move |acc| {
            let f = fetches_c.clone();
            async move {
                f.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut fresh = QuotaCard::new_base(acc.account_id.clone(), "antigravity", acc.masked_label(), "#739df5", "agy-vault");
                fresh.identity_hash = acc.identity_hash();
                fresh.captured_at = Some(now);
                fresh.windows = vec![QuotaWindow {
                    label: "Claude and GPT models · 7d".into(),
                    used_percent: Some(0.0),
                    resets_at: Some(now + ChronoDuration::days(7)),
                    duration_seconds: 604_800,
                    unlimited: false,
                    previous_reset: None,
                    pace_hint: None,
                    pace: None,
                    token_estimate: None,
                }];
                fresh
            }
        },
    )
    .await;
    assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 1, "expired reset window must bypass 15m cooldown cache");
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].windows[0].used_percent, Some(0.0));
}

#[test]
fn parse_codex_subscription_handles_active_inactive_and_manual_precedence() {
    let active_body = serde_json::json!({
        "plan_type": "pro",
        "is_active": true,
        "active_start": "2026-12-12T05:05:05Z",
        "active_until": "2027-01-12T05:05:05Z",
        "billing_period": "monthly",
        "will_renew": false,
        "entitlement": {
            "has_active_subscription": true,
            "expires_at": "2027-01-12T11:05:05+00:00",
            "renews_at": "2027-01-12T05:05:05+00:00"
        }
    });
    assert_eq!(
        codex::parse_codex_subscription(&active_body),
        codex::CodexSubscriptionFetch::Active(codex::CodexSubscriptionInfo {
            active_until: parse_ts(active_body.get("active_until")),
            will_renew: Some(false),
            billing_period: Some("monthly".into()),
        })
    );

    // Free account that previously had Pro still returns plan_type="pro" with is_active=false.
    let inactive_body = serde_json::json!({
        "plan_type": "pro",
        "is_active": false,
        "active_start": null,
        "active_until": null,
        "billing_period": "monthly",
        "will_renew": false,
        "entitlement": { "has_active_subscription": false }
    });
    assert_eq!(
        codex::parse_codex_subscription(&inactive_body),
        codex::CodexSubscriptionFetch::Inactive
    );

    // Provider live date always wins over manual override.
    let now = DateTime::parse_from_rfc3339("2026-12-30T12:00:00Z").unwrap().with_timezone(&Utc);
    let provider_until = DateTime::parse_from_rfc3339("2027-01-12T05:05:05Z").unwrap().with_timezone(&Utc);
    let mut settings = crate::settings::AppSettings::default();
    settings
        .set_manual_subscription("antigravity:id:1122334455667788", &[], "2026-12-15", "monthly", None)
        .unwrap();
    settings
        .set_manual_subscription("codex:id:9988776655443322", &[], "2028-01-01", "none", None)
        .unwrap();

    let mut codex_card = QuotaCard::new_base("codex.1", "codex", "Codex", "#45bfa3", "local");
    codex_card.identity_hash = Some("9988776655443322".into());
    codex_card.subscription_active_until = Some(provider_until);
    let projected_codex = codex_card.with_manual_subscription(&settings, now);
    assert_eq!(projected_codex.subscription_active_until, Some(provider_until));
    assert_eq!(projected_codex.benefits.subscription_source.as_deref(), Some("provider"));

    // AGY card without provider date inherits manual override with monthly rollover.
    let mut agy_ultra = QuotaCard::new_base("antigravity.local", "antigravity", "Antigravity", "#739df5", "agy-cli");
    agy_ultra.badge = Some("Google AI Ultra".into());
    agy_ultra.identity_hash = Some("1122334455667788".into());
    let projected_ultra = agy_ultra.with_manual_subscription(&settings, now);
    assert_eq!(projected_ultra.benefits.subscription_source.as_deref(), Some("manual"));
    assert_eq!(projected_ultra.benefits.subscription_renew_cycle.as_deref(), Some("monthly"));
    assert_eq!(
        projected_ultra.subscription_active_until.unwrap().with_timezone(&Local).format("%Y-%m-%d").to_string(),
        "2027-01-15"
    );

    // Downgraded free AGY account must NOT auto-roll a past date forward.
    agy_ultra.badge = Some("Free".into());
    let projected_free = agy_ultra.with_manual_subscription(&settings, now);
    assert_eq!(
        projected_free.subscription_active_until.unwrap().with_timezone(&Local).format("%Y-%m-%d").to_string(),
        "2026-12-15"
    );
}

#[test]
fn agy_reset_history_handles_none_same_deadline_stabilizer_aliases_idle_5h_and_backfill() {
    use crate::providers::strategy::{
        QuotaRateSample, backfill_agy_previous_reset_from_rate_history,
        canonical_reset_window_label, lookup_codex_previous_reset_checked,
        lookup_previous_reset, lookup_provider_previous_reset, update_codex_reset_history,
        update_provider_reset_history, window_duration_ticks,
    };

    let now = Utc::now();
    let sel = "antigravity.a1b2c3d4e5";
    let t_7d = now + ChronoDuration::days(4);
    let t_5h = now + ChronoDuration::hours(5);

    // 1) Canonical AGY window labels normalize across sources.
    assert_eq!(
        canonical_reset_window_label("antigravity", "Gemini · 7d"),
        canonical_reset_window_label("antigravity", "Gemini Models · 7d")
    );
    assert_eq!(
        canonical_reset_window_label("antigravity", "Claude/GPT · 7d"),
        canonical_reset_window_label("antigravity", "Claude and GPT models · 7d")
    );
    assert_eq!(
        canonical_reset_window_label("antigravity", "Claude / GPT · 5h"),
        canonical_reset_window_label("antigravity", "Claude and GPT models · 5h")
    );

    let mk_agy_card = |cap: DateTime<Utc>,
                       badge: Option<&str>,
                       wins: Vec<QuotaWindow>|
     -> QuotaCard {
        let mut c = QuotaCard::new_base(sel, "antigravity", "u***@gmail.com", "#739df5", "agy-vault");
        c.selector = Some(sel.into());
        c.badge = badge.map(String::from);
        c.windows = wins;
        c.captured_at = Some(cap);
        c.attempted_at = Some(cap);
        c
    };

    // 2) QuotaSnapshotStabilizer must pass AGY official same-resets_at reset (77.3% -> 0%)
    //    immediately on poll #1 without 3-poll / 15-45m cooldown reversion (both exact & alias labels)!
    let mut stab = QuotaSnapshotStabilizer::default();
    let mut s1 = vec![mk_agy_card(
        now - ChronoDuration::minutes(20),
        Some("g1-ultra-tier"),
        vec![QuotaWindow::new("Gemini Models · 7d", Some(77.3), Some(t_7d), 604_800)],
    )];
    stab.stabilize(&mut s1, now - ChronoDuration::minutes(20));
    assert_eq!(s1[0].windows[0].used_percent, Some(77.3));

    // Same label, same resets_at, sharp drop to 0.25% -> passes immediately on poll #1!
    let mut s2_same = vec![mk_agy_card(
        now - ChronoDuration::minutes(10),
        Some("Google AI Ultra"),
        vec![QuotaWindow::new("Gemini Models · 7d", Some(0.25), Some(t_7d), 604_800)],
    )];
    stab.stabilize(&mut s2_same, now - ChronoDuration::minutes(10));
    assert_eq!(
        s2_same[0].windows[0].used_percent,
        Some(0.25),
        "AGY official same-deadline reset must not be held/reverted by stabilizer"
    );

    // Seed high usage again, then drop across label alias (`Gemini Models · 7d` -> `Gemini · 7d`).
    let mut s3 = vec![mk_agy_card(
        now - ChronoDuration::minutes(5),
        Some("g1-ultra-tier"),
        vec![QuotaWindow::new("Gemini Models · 7d", Some(50.0), Some(t_7d), 604_800)],
    )];
    stab.stabilize(&mut s3, now - ChronoDuration::minutes(5));
    let mut s4_alias = vec![mk_agy_card(
        now,
        Some("Google AI Ultra"),
        vec![QuotaWindow::new("Gemini · 7d", Some(0.0), Some(t_7d), 604_800)],
    )];
    stab.stabilize(&mut s4_alias, now);
    assert_eq!(s4_alias[0].windows[0].used_percent, Some(0.0));

    // 3) AGY reset history captures:
    //    - same-resets_at official reset across 20m cooldown lag & label/badge variance (`77.3% -> 0.25%`)
    //    - `resets_at: Some -> None` (`Claude and GPT models · 7d` `100% -> 0%`, `resetsAt: null`)
    //    - guards idle rolling `5h` (`0% -> 0%` with rolling `resets_at = now + 5h`) against false resets
    let mut prov_hist = Map::new();
    let cap1 = now - ChronoDuration::minutes(20);
    let c_before = mk_agy_card(
        cap1,
        Some("g1-ultra-tier"),
        vec![
            QuotaWindow::new("Gemini · 7d", Some(77.3), Some(t_7d), 604_800),
            QuotaWindow::new("Claude/GPT · 7d", Some(100.0), Some(t_7d), 604_800),
            QuotaWindow::new("Gemini Models · 5h", Some(0.0), Some(t_5h - ChronoDuration::minutes(20)), 18_000),
        ],
    );
    update_provider_reset_history(&mut prov_hist, &[c_before], None, cap1);

    let c_after = mk_agy_card(
        now,
        Some("Google AI Ultra"), // badge variance must NOT invalidate AGY history!
        vec![
            // Label variance (`Gemini · 7d` -> `Gemini Models · 7d`), same resets_at, post-reset 0.25% usage!
            QuotaWindow::new("Gemini Models · 7d", Some(0.25), Some(t_7d), 604_800),
            // resets_at cleared to None upon reset!
            QuotaWindow::new("Claude and GPT models · 7d", Some(0.0), None, 604_800),
            // Idle 5h rolling resets_at +20m at 0% -> 0%: MUST NOT create a false reset!
            QuotaWindow::new("Gemini Models · 5h", Some(0.0), Some(t_5h), 18_000),
        ],
    );
    update_provider_reset_history(&mut prov_hist, &[c_after], None, now);

    let ticks_7d = window_duration_ticks("Gemini Models · 7d", 604_800);
    let ticks_5h = window_duration_ticks("Gemini Models · 5h", 18_000);
    let pr_gem = lookup_provider_previous_reset(
        &prov_hist,
        "antigravity",
        sel,
        "Gemini Models · 7d",
        ticks_7d,
        Some(now),
    )
    .expect("AGY Gemini official mid-cycle reset captured");
    assert!((pr_gem.remaining_percent - 22.7).abs() < 0.05);
    assert_eq!(pr_gem.captured_at, cap1);

    let pr_claude = lookup_provider_previous_reset(
        &prov_hist,
        "antigravity",
        sel,
        "Claude and GPT models · 7d",
        ticks_7d,
        Some(now),
    )
    .expect("AGY Claude/GPT resets_at->None reset captured");
    assert!((pr_claude.remaining_percent - 0.0).abs() < 0.05);
    assert_eq!(pr_claude.captured_at, cap1);

    assert!(
        lookup_provider_previous_reset(
            &prov_hist,
            "antigravity",
            sel,
            "Gemini Models · 5h",
            ticks_5h,
            Some(now),
        )
        .is_none(),
        "idle 0% -> 0% rolling 5h window must NEVER create false previousReset"
    );

    // 4) Offline gap > window_duration retains existing valid previousReset for BOTH Codex and AGY!
    let mut codex_hist = Map::new();
    let t0 = now - ChronoDuration::hours(12);
    let t1 = now - ChronoDuration::hours(9);
    let mk_codex = |cap: DateTime<Utc>, used_5h: f64, reset_5h: DateTime<Utc>, badge: &str| {
        let mut c = QuotaCard::new_base("codex.off", "codex", "Codex", "#45bfa3", "local");
        c.selector = Some("codex.off".into());
        c.badge = Some(badge.into());
        c.windows = vec![QuotaWindow::new("5h", Some(used_5h), Some(reset_5h), 18_000)];
        c.captured_at = Some(cap);
        c
    };
    update_codex_reset_history(
        &mut codex_hist,
        &[mk_codex(t0, 60.0, t0 + ChronoDuration::hours(2), "Pro")],
        t0,
    );
    update_codex_reset_history(
        &mut codex_hist,
        &[mk_codex(t1, 5.0, t1 + ChronoDuration::hours(5), "Pro")],
        t1,
    );
    assert_eq!(
        lookup_previous_reset(&codex_hist, "codex.off", "5h", ticks_5h)
            .unwrap()
            .remaining_percent,
        40.0
    );
    // 9h offline gap (> 5h window!) must NOT wipe the recorded 40% previousReset!
    update_codex_reset_history(
        &mut codex_hist,
        &[mk_codex(now, 10.0, now + ChronoDuration::hours(4), "Pro")],
        now,
    );
    assert_eq!(
        lookup_previous_reset(&codex_hist, "codex.off", "5h", ticks_5h)
            .expect("Codex previousReset must survive >5h offline gap")
            .remaining_percent,
        40.0
    );
    // Harmonized checked lookup enforces plan-match & `pr.captured_at < card.captured_at`.
    assert!(
        lookup_codex_previous_reset_checked(
            &codex_hist,
            "codex.off",
            "5h",
            ticks_5h,
            Some("plus"),
            Some(now),
        )
        .is_none(),
        "plan mismatch must reject Codex previousReset"
    );
    assert!(
        lookup_codex_previous_reset_checked(
            &codex_hist,
            "codex.off",
            "5h",
            ticks_5h,
            Some("chatgptpro"),
            Some(t0),
        )
        .is_none(),
        "pr.captured_at >= card.captured_at must reject Codex previousReset"
    );
    assert_eq!(
        lookup_codex_previous_reset_checked(
            &codex_hist,
            "codex.off",
            "5h",
            ticks_5h,
            Some("chatgptpro"),
            Some(now),
        )
        .unwrap()
        .remaining_percent,
        40.0
    );

    // 5) Idle AGY 5h rolling 0% -> 0% does NOT defeat QuotaRateHistory compaction!
    let mut idle_rh = QuotaRateHistory::default();
    let start = now - ChronoDuration::hours(120);
    for step in 0..=480 {
        let t = start + ChronoDuration::minutes(step * 15);
        let c = mk_agy_card(
            t,
            Some("Google AI Ultra"),
            vec![QuotaWindow::new(
                "Gemini Models · 5h",
                Some(0.0),
                Some(t + ChronoDuration::hours(5)),
                18_000,
            )],
        );
        idle_rh.record(&[c], t);
    }
    let compacted_5h = idle_rh.samples_for(sel, "Gemini Models · 5h");
    assert!(
        compacted_5h.len() < 150,
        "idle rolling 5h 0% points must compact instead of piling up: len={}",
        compacted_5h.len()
    );

    // 6) Non-destructive backfill from `quota-rate-history.json` populates AGY previousReset
    //    even when `quota-cache.json` has no `resetHistory` yet!
    let mut rate_hist = QuotaRateHistory::default();
    rate_hist.series.insert(
        format!("{sel}\0Gemini · 7d"),
        vec![
            QuotaRateSample {
                captured_at: now - ChronoDuration::hours(5),
                used_percent: 45.92,
                resets_at: Some(now - ChronoDuration::hours(4)),
            },
            QuotaRateSample {
                captured_at: now - ChronoDuration::hours(3),
                used_percent: 0.006,
                resets_at: Some(now + ChronoDuration::days(7) - ChronoDuration::hours(3)),
            },
            QuotaRateSample {
                captured_at: now - ChronoDuration::hours(1),
                used_percent: 12.0,
                resets_at: Some(now + ChronoDuration::days(7) - ChronoDuration::hours(3)),
            },
        ],
    );
    let agy_upgrade_card = mk_agy_card(
        now,
        Some("Google AI Ultra"),
        vec![QuotaWindow::new(
            "Gemini Models · 7d",
            Some(15.0),
            Some(now + ChronoDuration::days(7) - ChronoDuration::hours(3)),
            604_800,
        )],
    );
    let bf = backfill_agy_previous_reset_from_rate_history(
        &rate_hist,
        &agy_upgrade_card,
        &agy_upgrade_card.windows[0],
    )
    .expect("read-only backfill must derive 54.1% from quota-rate-history.json");
    assert!((bf.remaining_percent - 54.1).abs() < 0.05);
    assert_eq!(bf.captured_at, now - ChronoDuration::hours(5));

    // Verify `enrich_cards_with_map` applies the backfill automatically when resetHistory is empty.
    let mut upgrade_cards = vec![agy_upgrade_card.clone()];
    enrich_cards_with_map(&mut upgrade_cards, &Map::new(), None, Some(&rate_hist), None, now);
    let enriched_pr = upgrade_cards[0].windows[0]
        .previous_reset
        .as_ref()
        .expect("enrich_cards_with_map backfills AGY previousReset");
    assert!((enriched_pr.remaining_percent - 54.1).abs() < 0.05);

    // 7) Full disk round-trip: legacy `quota-cache.json` (only `codexResetHistory`, no `resetHistory`)
    //    + `quota-rate-history.json` immediately surfaces AGY `previousReset` on `load_cached()`
    //    without mutating disk, and `save_and_enrich_quota_cache` persists BOTH `codexResetHistory`
    //    and `resetHistory` compatibly!
    let tmp = std::env::temp_dir().join(format!(
        "ztb-agy-cache-rt-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&tmp).unwrap();
    let paths = AppPaths::for_data_dir(tmp.clone());
    let codex_key = format!("codex.legacy\x007d\0{}", 604_800_i64 * 10_000_000);
    let legacy_cache = serde_json::json!({
        "capturedAt": now,
        "cards": [
            {
                "key": "codex.legacy",
                "provider": "codex",
                "label": "Codex",
                "badge": "pro",
                "accent": "#45bfa3",
                "active": true,
                "selector": "codex.legacy",
                "source": "local",
                "windows": [{
                    "label": "7d",
                    "usedPercent": 10.0,
                    "resetsAt": now + ChronoDuration::days(6),
                    "durationSeconds": 604_800
                }],
                "capturedAt": now
            },
            {
                "key": sel,
                "provider": "antigravity",
                "label": "u***@gmail.com",
                "badge": "Google AI Ultra",
                "accent": "#739df5",
                "active": false,
                "selector": sel,
                "source": "agy-vault",
                "windows": [{
                    "label": "Gemini Models · 7d",
                    "usedPercent": 15.0,
                    "resetsAt": now + ChronoDuration::days(7) - ChronoDuration::hours(3),
                    "durationSeconds": 604_800
                }],
                "capturedAt": now
            }
        ],
        "codexResetHistory": {
            codex_key: {
                "plan": "pro",
                "remainingPercent": 90.0,
                "resetsAt": now + ChronoDuration::days(6),
                "capturedAt": now,
                "previousReset": {
                    "remainingPercent": 33.5,
                    "capturedAt": now - ChronoDuration::days(1)
                }
            }
        }
    });
    let legacy_bytes = serde_json::to_vec(&legacy_cache).unwrap();
    fs::write(paths.quota_cache_path(), &legacy_bytes).unwrap();
    rate_hist.save(&paths);

    // Cold read-only `load_cached()` derives AGY previousReset from rate history without modifying disk.
    let engine = QuotaEngine::new(paths.clone());
    let loaded = engine.load_cached();
    assert_eq!(fs::read(paths.quota_cache_path()).unwrap(), legacy_bytes);
    let loaded_codex = loaded.cards.iter().find(|c| c.key == "codex.legacy").unwrap();
    assert_eq!(
        loaded_codex.windows[0].previous_reset.as_ref().unwrap().remaining_percent,
        33.5
    );
    let loaded_agy = loaded.cards.iter().find(|c| c.key == sel).unwrap();
    assert_eq!(loaded_agy.source, "agy-vault");
    assert!(
        (loaded_agy.windows[0].previous_reset.as_ref().unwrap().remaining_percent - 54.1).abs()
            < 0.05
    );

    // `save_and_enrich_quota_cache` persists BOTH `codexResetHistory` AND `resetHistory`!
    let mut fresh_cards = vec![loaded_codex.clone(), agy_upgrade_card];
    save_and_enrich_quota_cache(&paths, &mut fresh_cards, false, now);
    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(paths.quota_cache_path()).unwrap()).unwrap();
    assert!(persisted.get("codexResetHistory").and_then(|v| v.as_object()).is_some_and(|m| !m.is_empty()));
    assert!(persisted.get("resetHistory").and_then(|v| v.as_object()).is_some_and(|m| !m.is_empty()));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn parse_cached_card_preserves_source_auth_errors_and_cockpit_agy_reimport_guard() {
    // 1) `parse_cached_card` preserves original `source` instead of downgrading to `"cache"`.
    let live_agy = parse_cached_card(&serde_json::json!({
        "key": "antigravity.abc",
        "provider": "antigravity",
        "label": "AGY",
        "source": "agy-vault",
        "windows": []
    }))
    .unwrap();
    assert_eq!(live_agy.source, "agy-vault");
    let legacy_cockpit = parse_cached_card(&serde_json::json!({
        "key": "cockpit:antigravity:u1",
        "provider": "antigravity",
        "label": "AGY",
        "source": "cockpit-cache",
        "windows": []
    }))
    .unwrap();
    assert_eq!(legacy_cockpit.source, "cockpit-cache");
    let missing_source = parse_cached_card(&serde_json::json!({
        "key": "codex.legacy",
        "provider": "codex",
        "label": "Codex",
        "windows": []
    }))
    .unwrap();
    assert_eq!(missing_source.source, "cache");

    // 2) `is_auth_error_text` recognizes AGY `auth_required` and `ineligible`.
    assert!(is_auth_error_text("auth_required"));
    assert!(is_auth_error_text("ineligible"));
    assert!(!is_auth_error_text("network timeout"));
    assert!(!is_auth_error_text("decode error"));

    // 3) Cockpit re-import with `expires_at: None` must NOT clobber freshly rotated opaque `ya29.*` AGY token.
    let tmp = std::env::temp_dir().join(format!(
        "ztb-agy-reimport-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&tmp).unwrap();
    let paths = AppPaths::for_data_dir(tmp.clone());
    let now = Utc::now();
    let rotated = accounts::ImportedProviderAccount {
        account_id: "antigravity.deadbeef01".into(),
        provider: "antigravity".into(),
        label: "a***e@gmail.com".into(),
        email: Some("alice@gmail.com".into()),
        login: None,
        plan: Some("Google AI Ultra".into()),
        access_token: fixture_agy_token("fresh-rotated-token"),
        refresh_token: "1//fresh-rotated-refresh".into(),
        token_type: Some("Bearer".into()),
        expires_at: Some(now + ChronoDuration::minutes(50)),
        oauth_client_key: Some("antigravity_unified".into()),
        token_endpoint: None,
        client_id: None,
        subscription_active_until: None,
        import_source: "cockpit".into(),
        imported_at: Some(now - ChronoDuration::hours(2)),
        verified_at: Some(now),
        updated_at: Some(now),
    };
    accounts::save_provider_account_selection(&paths, &[], &[rotated]).unwrap();

    let stale_reimport = accounts::ImportedProviderAccount {
        account_id: "antigravity.deadbeef01".into(),
        provider: "antigravity".into(),
        label: "a***e@gmail.com".into(),
        email: Some("alice@gmail.com".into()),
        login: None,
        plan: Some("g1-ultra-tier".into()),
        access_token: fixture_agy_token("stale-cockpit-token"),
        refresh_token: "1//stale-cockpit-refresh".into(),
        token_type: Some("Bearer".into()),
        expires_at: None, // Cockpit envelope omitted expiry!
        oauth_client_key: Some("antigravity_unified".into()),
        token_endpoint: None,
        client_id: None,
        subscription_active_until: None,
        import_source: "cockpit".into(),
        imported_at: Some(now),
        verified_at: None,
        updated_at: Some(now),
    };
    let (_, rows) =
        accounts::save_provider_account_selection(&paths, &[], &[stale_reimport]).unwrap();
    let stored = rows.get("antigravity.deadbeef01").unwrap();
    assert_eq!(stored.access_token, "ya29.fresh-rotated-token");
    assert_eq!(stored.refresh_token, "1//fresh-rotated-refresh");
    assert!(stored.expires_at.is_some());
    let _ = fs::remove_dir_all(&tmp);
}
