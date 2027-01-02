//! Native Direct2D smoke render. The popup stays hidden and never captures the desktop.
use super::*;
use serde_json::json;
use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use zgs_core::ledger::{HeatmapDay, PeriodGrandTotal};
use zgs_core::providers::{
    PreviousResetInfo, QuotaCard, QuotaWindow,
    strategy::{CodexResetCards, PaceInfo},
};
use zgs_core::router::RouterDayBucket;
use zgs_core::sysmetrics::ProcessGroupMetric;

fn pixels(renderer: &PreviewRenderer) -> Vec<u8> {
    let surface = &renderer.surface;
    let mut bmp = BITMAP::default();
    let size = std::mem::size_of::<BITMAP>() as i32;
    unsafe {
        assert_eq!(GetObjectW(surface.bitmap.into(), size, Some((&raw mut bmp).cast())), size);
        assert!(!bmp.bmBits.is_null());
        std::slice::from_raw_parts(bmp.bmBits.cast::<u8>(), (surface.width * surface.height * 4) as usize)
            .to_vec()
    }
}

fn check_frame(renderer: &PreviewRenderer, name: &str) {
    assert_ne!(renderer.last_sig, 0, "{name}");
    let surface = &renderer.surface;
    let mut data = pixels(renderer);
    assert!(data.as_chunks::<4>().0.iter().filter(|p| p[1] >= 140).count() > 250);
    let Some(dir) = std::env::var_os("ZGSTOKENBAR_PREVIEW_DIR") else {
        return;
    };
    for p in data.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        let a = p[3];
        if a != 0 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255) / a as u32).min(255) as u8;
            }
        }
    }
    let file = std::fs::File::create_new(std::path::Path::new(&dir).join(format!("{name}.png"))).unwrap();
    let mut encoder = png::Encoder::new(file, surface.width, surface.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&data).unwrap();
}

#[test]
fn router_card_separates_live_lease_wait_and_idle_after_reuse() {
    let mut view = json!({
        "slots":[{"slotId":"Slot B","state":"clean","updatedAt":1,"pkgAffinity":{"taskId":"old"}},
                 {"slotId":"Slot A","state":"leased","leaseSubmissionId":"new","leasedAt":9885}],
        "active":[{"id":"stale","slotId":"Slot A","displayName":"old","startedAt":3,"phase":"blocked_needs_operator"},
                  {"id":"last","slotId":"Slot B","displayName":"old","startedAt":4,"phase":"blocked_needs_operator"},
                  {"id":"new","slotId":"Slot A","displayName":"Current","startedAt":30,"createdAt":9285,"phase":"verifying"}],
        "queued":[{"displayName":"Next","createdAt":9969,"startedAt":8,"updatedAt":9988}]
    });
    zgs_core::router::stamp_verify_clocks(&mut view, 10000.);
    let r = RouterOverview { available:true, stale:true, running_count:1, queued_count:1,
        verify_overview:Some(view), observed_at:chrono::DateTime::from_timestamp(10000,0), ..Default::default() };
    let ui=PreviewState { pointer:Some((377,108)), pinned:true, ..Default::default() };
    let card=PreviewCard::router(&r,"today",&ui,true);
    for text in ["Slot A  ·  Current","1m 55s","Slot B","空闲","等 31s","占槽 1m 55s  ·  排队 10m 00s  ·  Slot A  ·  Current"] {
        assert!(card.contains_label(text), "missing {text}");
    }
    let en = PreviewCard::router(&r,"today",&ui,false);
    assert!(en.contains_label("Idle") && en.contains_label("Wait 31s"));
    assert!(!en.contains_label("Slot B  ·  old"));
}

#[test]
fn router_card_shows_v6_m5_9950_checkin_compute_admission_and_separates_blocked() {
    let mut active: Vec<serde_json::Value> = (0..40)
        .map(|i| {
            json!({
                "id": format!("blk-{i}"),
                "slotId": "POB_Headless_03",
                "displayName": format!("verify:old-blocked-{i}"),
                "phase": "blocked_needs_operator",
                "outcome": "unknown",
                "createdAt": 9000 + i
            })
        })
        .collect();
    active.push(json!({
        "id": "live-m5",
        "slotId": "POB_M5_Verify_03",
        "displayName": "land:pob-m5-equal-checkin",
        "phase": "verifying",
        "outcome": null,
        "finishedAt": null,
        "createdAt": 9900,
        "startedAt": 9940
    }));
    let mut view = json!({
        "slots": [
            {"slotId":"POB_GUI","hostId":"local","state":"clean","capabilities":["checkin","gui"],"loadedChangeset":21188},
            {"slotId":"POB_Headless","hostId":"local","displayLabel":"POB 无头","state":"clean","capabilities":["checkin","headless"],"loadedChangeset":21187},
            {"slotId":"POB_Headless_02","hostId":"local","displayLabel":"POB 无头","state":"clean","capabilities":["checkin","headless"],"loadedChangeset":21187},
            {"slotId":"POB_Headless_03","hostId":"local","displayLabel":"POB 无头","state":"recovering","capabilities":["checkin","headless"],"loadedChangeset":21187},
            {"slotId":"POB_M5_Verify_01","hostId":"zgs-dev-macos-01","displayLabel":"POB 无头","state":"clean","capabilities":["checkin","headless"],"loadedChangeset":21188},
            {"slotId":"POB_M5_Verify_02","hostId":"zgs-dev-macos-01","displayLabel":"POB 无头","state":"clean","capabilities":["checkin","headless"],"loadedChangeset":21189},
            {"slotId":"POB_M5_Verify_03","hostId":"zgs-dev-macos-01","displayLabel":"POB 无头","state":"leased","leaseSubmissionId":"live-m5","leasedAt":9940,"capabilities":["checkin","headless"],"loadedChangeset":21188},
            {"slotId":"ZE_M5_Verify_01","hostId":"zgs-dev-macos-01","state":"clean","capabilities":["compile","headless"],"loadedChangeset":null,"loadedRev":"73e83d5ae0d10fced122db573b4fd65734a681b1"}
        ],
        "active": active,
        "queued": []
    });
    let health = json!({
        "ok": true,
        "engine": "v6-rust",
        "draining": false,
        "rolloutPaused": false,
        "inFlight": 1,
        "admission": {
            "availableMb": 11800.0,
            "commitHeadroomMb": 18000.0,
            "cpuPercent": 74.0,
            "limit": 3,
            "pressure": "normal",
            "startBudgetMb": 5400
        },
        "compute": {
            "fresh": true,
            "mode": "managed",
            "warmOnly": false,
            "revision": "f962c1661470edae81c88aae37029ec75611535d",
            "target": {"release_seq": 1441},
            "nodes": {
                "local": {"limit": 0, "capacity": 4, "reason": "memory_constrained"},
                "zgs-dev-macos-01": {"limit": 3, "capacity": 3, "reason": "dispatchable"}
            }
        }
    });
    let ca = zgs_core::router::enrich_verify_overview(&mut view, Some(&health), "v6-direct", 10000.);
    let r = RouterOverview {
        available: true,
        stale: true,
        state: "running".into(),
        running_count: 1,
        verify_blocked_count: 40,
        verify_source: Some("v6-direct".into()),
        compute_admission: ca,
        verify_overview: Some(view),
        observed_at: chrono::DateTime::from_timestamp(10000, 0),
        ..Default::default()
    };

    // Unhovered card shows Compute Admission footer, 40 historical blocked separated from 1 live run,
    // M5/9950 labels, checkin vs verify-only badges, cs21188 vs 73e83d5, and never "POB 无头".
    let zh = PreviewCard::router(&r, "today", &PreviewState::default(), true);
    assert!(zh.contains_label("9950 0/4 内存受限 · M5 3/3 可派单"));
    assert!(zh.contains_label("历史阻塞") && zh.contains_label("40"));
    assert!(zh.contains_text("[M5] POB_M5_Verify_03 · 签入 · land:pob-m5-equal-checkin"));
    assert!(zh.contains_text("[M5] ZE_M5_Verify_01 · 仅验 73e83d5"));
    assert!(zh.contains_text("[9950] POB_Headless_03 · 签入 cs21187"));
    assert!(!zh.contains_text("POB 无头"));
    assert!(!zh.contains_text("old-blocked-0"));

    let en = PreviewCard::router(&r, "today", &PreviewState::default(), false);
    assert!(en.contains_label("9950 0/4 mem limited · M5 3/3 ready"));
    assert!(en.contains_label("Hist blk"));
    assert!(en.contains_text("[M5] ZE_M5_Verify_01 · Verify 73e83d5"));

    // Hovering row 1 (live leased M5 slot) surfaces full occupied + queue + host/checkin/cs21188 detail.
    let hovered_slot = PreviewCard::router(
        &r,
        "today",
        &PreviewState { pointer: Some((377, 108)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(hovered_slot.detail(), "task");
    assert!(hovered_slot.contains_text("占槽 1m 00s · 排队 40s · [M5 · 签入 · cs21188] POB_M5_Verify_03"));

    // Hovering compute admission footer inspects engine + seq + rev + RAM + CPU.
    let hovered_adm = PreviewCard::router(
        &r,
        "today",
        &PreviewState { pointer: Some((120, 408)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(hovered_adm.detail(), "admission");
    assert!(hovered_adm.contains_text("v6-rust · #1441 · f962c16"));
}

#[test]
fn router_card_surfaces_godot_scheduler_active_queued_and_legacy() {
    use zgs_core::router::{GodotAdmissionOverview, GodotLeaseEntry};

    let now = 1_700_000_200.0;
    let obs = DateTime::<Utc>::from_timestamp(now as i64, 0).unwrap();
    let r = RouterOverview {
        available: true,
        stale: true,
        observed_at: Some(obs),
        state: "running".into(),
        running_count: 2,
        queued_count: 2,
        godot_admission: Some(GodotAdmissionOverview {
            available: true,
            scope: "v1".into(),
            active_count: 2,
            active_gpu_count: 1,
            active_exclusive_count: 1,
            active_cpu_count: 1,
            queued_count: 2,
            queued_gpu_count: 2,
            queued_exclusive_count: 0,
            legacy_waiter_count: 1,
            active: vec![
                GodotLeaseEntry {
                    lease_id: "g_ex".into(),
                    pid: 4100,
                    gpu: true,
                    exclusive: true,
                    mode: "play".into(),
                    project: Some("zgs-project-5".into()),
                    host: None,
                    seq: None,
                    fair_level: 2,
                    since_unix: Some(now - 35.0),
                },
                GodotLeaseEntry {
                    lease_id: "g_cpu".into(),
                    pid: 4101,
                    gpu: false,
                    exclusive: false,
                    mode: "test".into(),
                    project: Some("zeroengine-godot".into()),
                    host: Some("M5".into()),
                    seq: None,
                    fair_level: 2,
                    since_unix: Some(now - 12.0),
                },
            ],
            queued: vec![
                GodotLeaseEntry {
                    lease_id: "w_old".into(),
                    pid: 4200,
                    gpu: true,
                    exclusive: false,
                    mode: "play".into(),
                    project: None,
                    host: None,
                    seq: Some(199),
                    fair_level: 0,
                    since_unix: Some(now - 120.0),
                },
                GodotLeaseEntry {
                    lease_id: "w_v2".into(),
                    pid: 4201,
                    gpu: true,
                    exclusive: false,
                    mode: "record".into(),
                    project: Some("zgs-project-5".into()),
                    host: None,
                    seq: Some(235),
                    fair_level: 2,
                    since_unix: Some(now - 15.0),
                },
            ],
        }),
        ..Default::default()
    };

    let zh = PreviewCard::router(&r, "today", &PreviewState::default(), true);
    assert!(zh.contains_text("Godot 调度 (2/2)"));
    assert!(zh.contains_text("旧副本 1"));
    assert!(zh.contains_text("[GPU独占] zgs-project-5 · play"));
    assert!(zh.contains_text("[M5] [CPU] zeroengine-godot · test"));
    assert!(zh.contains_text("#199 [GPU] play [旧版]"));
    assert!(zh.contains_text("#235 [GPU] zgs-project-5"));
    assert!(!zh.contains_text("当前无运行或排队任务"));

    let en = PreviewCard::router(&r, "today", &PreviewState::default(), false);
    assert!(en.contains_text("Godot (2/2)"));
    assert!(en.contains_text("1 legacy"));
    assert!(en.contains_text("[GPU-EX] zgs-project-5 · play"));
    assert!(en.contains_text("#199 [GPU] play [old]"));
    assert!(!en.contains_text("No active or queued jobs"));

    // Hovering row 3 (legacy waiter #199) surfaces full Godot detail including fair status & PID, without duplicating mode.
    let hovered = PreviewCard::router(
        &r,
        "today",
        &PreviewState { pointer: Some((377, 160)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(hovered.detail(), "task");
    assert!(hovered.contains_text("Godot 排队 #199 · 等 2m 00s · [GPU] play · 旧版副本 · PID 4200"));
    assert!(!hovered.contains_text("play · play"));

    // Idle Godot admission still renders a persistent section aligned with Unity idle slots.
    let idle_r = RouterOverview {
        available: true,
        stale: true,
        observed_at: Some(obs),
        state: "idle".into(),
        godot_admission: Some(GodotAdmissionOverview {
            available: false,
            scope: "v1".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let idle_zh = PreviewCard::router(&idle_r, "today", &PreviewState::default(), true);
    assert!(idle_zh.contains_text("Godot 调度 (0/0)"));
    assert!(idle_zh.contains_text("动态并发池 · GPU / CPU"));
    assert!(idle_zh.contains_label("空闲"));
    let idle_en = PreviewCard::router(&idle_r, "today", &PreviewState::default(), false);
    assert!(idle_en.contains_text("Godot (0/0)"));
    assert!(idle_en.contains_text("Dynamic pool · GPU / CPU"));
    assert!(idle_en.contains_label("Idle"));
    let idle_hover = PreviewCard::router(
        &idle_r,
        "today",
        &PreviewState { pointer: Some((377, 108)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(idle_hover.detail(), "task");
    assert!(idle_hover.contains_text("Godot 调度空闲 · scope v1 · 当前无运行或排队任务"));

    // Godot today summary renders on today's date, invalidates PreviewCard signature, and suppresses stale days.
    let today_str = Local::now().format("%Y-%m-%d").to_string();
    let mut with_today = idle_r.clone();
    with_today.history_days = vec![zgs_core::router::RouterDayBucket {
        date: today_str.clone(),
        total: 10,
        completed: 10,
        failed: 0,
        cancelled: 0,
        dispatched_count: 10,
        measured_count: 10,
        occupied_seconds: 1000.0,
        execution_seconds: 800.0,
        cleanup_seconds: 100.0,
        editor_active_seconds: 800.0,
        router_overhead_seconds: 100.0,
        non_editor_script_seconds: 0.0,
        unmeasured_seconds: 0.0,
        zero_editor_script_count: 0,
    }];
    with_today.godot_today = Some(zgs_core::router::GodotDailySummary {
        day: today_str.clone(),
        runs: 25,
        passed: 23,
        failed: 2,
        m5_runs: 20,
        local_runs: 5,
        occupied_seconds: 600.0,
        avg_exec_seconds: 24.0,
        median_exec_seconds: 30.0,
        avg_wait_seconds: 0.4,
        verify_runs: 20,
        verify_median_exec_seconds: Some(20.0),
        m5_verify_runs: 16,
        m5_verify_median_seconds: Some(15.0),
        record_runs: 5,
    });
    let today_zh = PreviewCard::router(&with_today, "today", &PreviewState::default(), true);
    assert!(today_zh.contains_text("Godot (0/0) · 25条 · 快 5.0x (M5 80%)"));
    assert!(today_zh.contains_text("今日占 10m · 验测中位 20s · 通过 23/25"));
    let mut rec_only = with_today.clone();
    rec_only.godot_today.as_mut().unwrap().verify_runs = 0;
    rec_only.godot_today.as_mut().unwrap().verify_median_exec_seconds = None;
    rec_only.godot_today.as_mut().unwrap().record_runs = 5;
    let rec_only_zh = PreviewCard::router(&rec_only, "today", &PreviewState::default(), true);
    assert!(rec_only_zh.contains_text("Godot (0/0) · 今日 25 条 (M5 80%)"));
    assert!(!rec_only_zh.contains_text("快 "));
    assert_ne!(
        idle_zh.signature(620, 412, 96, "dark"),
        today_zh.signature(620, 412, 96, "dark"),
        "updating godot_today must invalidate PreviewCard signature"
    );

    let mut stale_day = with_today.clone();
    stale_day.godot_today.as_mut().unwrap().day = "2020-01-01".into();
    let stale_zh = PreviewCard::router(&stale_day, "today", &PreviewState::default(), true);
    assert!(stale_zh.contains_text("Godot 调度 (0/0)"));
    assert!(stale_zh.contains_text("动态并发池 · GPU / CPU"));
    assert!(!stale_zh.contains_text("今日 25 条"));
}

#[test]
fn native_hover_frames() {
    let now = Utc::now();
    let mut ring: QuotaCard = serde_json::from_value(json!({
        "provider":"antigravity","key":"agy.1","active":true,"source":"api",
        "label":"AGY","badge":"Ultra","accountHint":"st***@example.com",
        "accent":"#60a5fa","capturedAt":now - chrono::Duration::minutes(3),"windows":[]
    }))
    .unwrap();
    ring.windows = [
        ("Gemini Pro · 5h", 28.0, 5, 3),
        ("Gemini Flash · 5h", 12.0, 5, 2),
        ("Gemini Pro · 7d", 54.0, 168, 69),
    ]
    .into_iter()
    .map(|(name, used, hours, left)| QuotaWindow {
        label: name.into(),
        used_percent: Some(used),
        duration_seconds: hours * 3600,
        resets_at: Some(now + chrono::Duration::hours(left) + chrono::Duration::minutes(15)),
        unlimited: false,
        previous_reset: None,
        pace_hint: None,
        pace: None,
        token_estimate: None,
    })
    .collect();
    let mut codex = ring.clone();
    codex.provider = "codex".into();
    codex.key = "test-codex".into();
    codex.label = "Codex · 1".into();
    codex.badge = Some("Pro".into());
    codex.subscription_active_until = Some(now + chrono::Duration::days(17));
    codex.credits_balance = Some(127.5);
    codex.reset_cards = Some(CodexResetCards {
        available_count: 2,
        applicable_count: Some(1),
        next_expiry: Some(now + chrono::Duration::days(4)),
    });
    codex.windows.remove(1);
    for (i, w) in codex.windows.iter_mut().enumerate() {
        w.label = if i == 0 { "5h".into() } else { "7d".into() };
        w.previous_reset = Some(PreviousResetInfo {
            remaining_percent: if i == 0 { 23.8 } else { 0. },
            captured_at: now - chrono::Duration::hours(1),
        });
        w.pace = Some(PaceInfo {
            status: "safe".into(),
            projected_remaining_percent: Some(if i == 0 { 19.5 } else { 8.2 }),
            hours_to_empty: None,
            label_zh: "按当前节奏可用至重置".into(),
            label_en: "On track through reset".into(),
        });
    }
    let mut tokens = UnifiedTokenSummary {
        today_total: 82_100_000,
        all_time_total: 1_149_521_213_256,
        day_average_84d: 71_200_000,
        week_average_12w: 498_400_000,
        today_usd_estimate: Some(41.22),
        ..Default::default()
    };
    tokens.period_totals.insert(
        "today".into(),
        PeriodGrandTotal { tokens: tokens.today_total, cache_hit_percent: Some(89.1), ..Default::default() },
    );
    tokens.heatmap_84d = (0..84)
        .map(|i| HeatmapDay {
            date: (now - chrono::Duration::days(83 - i)).date_naive().to_string(),
            total: (i * 991 + i * i * 11) % 421 * 250000,
            by_provider: Default::default(),
        })
        .collect();
    tokens.periods.insert(
        "today".into(),
        vec![
            serde_json::from_value(json!({
                "providerId":"codex","displayName":"Codex","tokens":32400501,"sharePercent":39.5,
                "inputTokens":28000000,"cacheReadTokens":24000000,"cacheWriteTokens":0,"cacheHitPercent":85.7
            }))
            .unwrap(),
        ],
    );
    let mut rate = LiveOutputRate {
        captured_at: now,
        total_tok_s: Some(186.4),
        window_seconds: 30,
        measured_tok_s: 121.2,
        estimated_tok_s: 65.2,
        latest_response_at: Some(now - chrono::Duration::seconds(4)),
        generating_count: 3,
        tools_count: 1,
        active_session_count: 5,
        sparkline_60s: (0..60)
            .map(|i| (i as f64 * 0.43).sin() * 22.0 + (i as f64 * 0.16).sin() * 38.0 + 74.0 + i as f64 * 1.78)
            .collect(),
        active_models: vec![
            zgs_core::rate::ActiveModelCount {
                label: "Astra".into(),
                provider_id: "codex".into(),
                count: 2,
                generating: 2,
                tools: 0,
                pending: false,
            },
            zgs_core::rate::ActiveModelCount {
                label: "Neon".into(),
                provider_id: "agy".into(),
                count: 1,
                generating: 1,
                tools: 0,
                pending: false,
            },
            zgs_core::rate::ActiveModelCount {
                label: "Opus".into(),
                provider_id: "claude".into(),
                count: 1,
                generating: 0,
                tools: 1,
                pending: false,
            },
        ],
        ..Default::default()
    };
    rate.sparkline_60s[59] = 186.4;
    for (id, name, speed, est, generating) in [
        ("codex", "Codex", 98.4, 43.2, 2),
        ("agy", "AGY", 51.7, 22.0, 1),
        ("claude", "Claude", 24.1, 0.0, 0),
        ("grok", "Grok", 12.2, 0.0, 0),
    ] {
        let prov_models = rate
            .active_models
            .iter()
            .filter(|m| m.provider_id == id)
            .cloned()
            .collect();
        rate.providers.push(zgs_core::rate::ProviderRateShare {
            provider_id: id.into(),
            display_name: name.into(),
            window_tok_s: speed,
            confirmed_tok_s: speed - est,
            estimated_tok_s: est,
            last_response_tok_s: Some(speed * 1.2),
            share_percent: speed / 1.864,
            generating,
            tools: usize::from(id == "claude"),
            latest_at: Some(now),
            sparkline_60s: rate.sparkline_60s.iter().map(|n| n * speed / 186.4).collect(),
            active_models: prov_models,
        });
    }
    let sys = SystemMetricsSnapshot {
        captured_at: now,
        logical_cpus: 32,
        cpu_percent: Some(37.2),
        memory_percent: Some(62.7),
        memory_used_bytes: 40 << 30,
        memory_total_bytes: 64 << 30,
        disk_percent: Some(14.8),
        disk_read_bps: Some(33700000.),
        disk_write_bps: Some(4730000.),
        gpu_percent: Some(42.1),
        gpu_top_engine: Some("3D".into()),
        gpu_active_processes: 7,
        net_rx_bps: Some(5620192.),
        net_tx_bps: Some(311606.),
        net_util_percent: Some(4.1),
        net_interfaces: 2,
        net_total_rx_bytes: 182 << 30,
        net_total_tx_bytes: 37 << 30,
        net_since: Some(now - chrono::Duration::days(4)),
        net_saved_at: Some(now),
        net_save_failed: false,
        top_processes: ["Unity Editor", "Code", "Rust Analyzer", "WebView2", "Explorer"]
            .iter()
            .enumerate()
            .map(|(i, &name)| ProcessGroupMetric {
                name: name.into(),
                count: i + 1,
                cpu_percent: 15.3 / (i + 1) as f64,
                memory_bytes: 8_491_182_080 / (i + 1) as u64,
                gpu_percent: 13.0 / (i + 1) as f64,
            })
            .collect(),
    };
    let mut router = RouterOverview {
        available: true,
        state: "running".into(),
        running_count: 2,
        queued_count: 2,
        verify_queued_count: 2,
        active_views: vec![
            json!({"projectName":"POB","state":"running","headline":"战斗场景与资源引用检查","startedAt":now.timestamp()-197}),
        ],
        verify_overview: Some(
            json!({"slots":[{"slotId":"v1","state":"leased","displayLabel":"Verify 01","leaseSubmissionId":"live","leasedAt":now.timestamp()-53},
                            {"slotId":"v2","state":"clean","displayLabel":"Verify 02","pkgAffinity":{"taskId":"old"}}],
            "active":[{"slotId":"v1","id":"old","displayName":"旧任务","startedAt":now.timestamp()-72000,"phase":"blocked_needs_operator"},
                      {"slotId":"v1","id":"live","displayName":"编辑器回归测试","createdAt":now.timestamp()-373,"startedAt":now.timestamp()-93,"phase":"verifying"}],
            "queued":[{"project":"POB","displayName":"道具交互测试","createdAt":now.timestamp()-132},{"project":"P5","displayName":"场景冒烟测试","createdAt":now.timestamp()-47}]}),
        ),
        history_days: vec![RouterDayBucket {
            date: Local::now().format("%Y-%m-%d").to_string(),
            total: 42,
            completed: 39,
            failed: 2,
            cancelled: 1,
            measured_count: 42,
            dispatched_count: 42,
            occupied_seconds: 10540.,
            editor_active_seconds: 8111.,
            execution_seconds: 8111.,
            cleanup_seconds: 682.,
            router_overhead_seconds: 1747.,
            ..Default::default()
        }],
        ..Default::default()
    };
    zgs_core::router::stamp_verify_clocks(router.verify_overview.as_mut().unwrap(), now.timestamp() as f64);
    let (w, h) = PreviewRenderer::unified_logical_size();
    let mut renderer = PreviewRenderer::new().unwrap();
    for (dpi, zh) in [(96, true), (120, true), (144, false)] {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                w * dpi / 96,
                h * dpi / 96,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        if dpi == 96 {
            // Register only on this hidden fixture HWND. No pointer injection.
            let listener = crate::dismiss::PressListener::attach(hwnd).expect("listen on preview");
            assert!(crate::dismiss::PressListener::attach(hwnd).is_none());
            drop(listener);
            drop(crate::dismiss::PressListener::attach(hwnd).expect("release on dismiss"));
        }
        let dpi = dpi as u32;
        let palette = "midnight";
        renderer.warm(hwnd);
        let turns = [
            ("codex", "修复实时吞吐与重放归属", "gpt-6.3-astra", "max", 98.4, "generating"),
            ("agy", "场景灯光与材质检查", "gemini-4-neon", "xhigh", 51.7, "generating"),
            ("claude", "战斗逻辑集成测试", "opus", "high", 24.1, "tools"),
            ("grok", "整理本周用量统计", "grok-4", "", 12.2, "completed"),
            ("codex", "发布包验收", "gpt-6.3-astra", "", 0.0, "completed"),
        ]
        .into_iter()
        .map(|(id, title, model, effort, output, phase)| {
            serde_json::from_value(json!({
                "providerId":id,"sessionId":id,"instanceLabel":zgs_core::rate::provider_display_name(id),"turnId":"t","title":title,"model":model,
                "effort":effort,"startedAt":now,"observedAt":now,"outputTokens":500,"elapsedSeconds":20,
                "completed":phase=="completed","interrupted":false,"stale":false,"windowTokS":output,
                "firstTokenSeconds":1.4,"lastResponseTokS":68.9,"turnAvgTokS":25.0,"inputTokens":17680,"cacheHitPercent":83.4,
                "estimatedTokS":if phase=="generating"{10.0}else{0.0},"phase":phase
            }))
            .unwrap()
        })
        .collect::<Vec<_>>();
        let ui = PreviewState::default();
        let turns: Vec<zgs_core::scanner::ConversationTurn> = turns;
        let chats = (1..=9)
            .map(|i| {
                let mut t = turns[0].clone();
                t.title = Some(format!("Chat {i}"));
                t
            })
            .collect::<Vec<_>>();
        let mut long_queue = router.clone();
        long_queue.verify_overview =
            Some(json!({"queued":(1..=20).map(|i|json!({"displayName":format!("Job {i}")})).collect::<Vec<_>>()}));
        long_queue.queued_count = 20;
        long_queue.verify_queued_count = 20;
        let mut long_sys = sys.clone();
        long_sys.top_processes = (1..=9)
            .map(|i| {
                let mut p = sys.top_processes[0].clone();
                p.name = format!("Process {i}");
                p
            })
            .collect();
        let mut long_quota = ring.clone();
        long_quota.windows = (1..=8)
            .map(|i| {
                let mut w = ring.windows[0].clone();
                w.label = format!("Group {i}");
                w
            })
            .collect();
        for pinned in [false, true] {
            for (name, target, cursor, last) in [
                ("provider", PreviewTarget::Rate, (46, 270), "Chat 9"),
                ("sessions", PreviewTarget::Rate, (403, 116), "Chat 9"),
                ("processes", PreviewTarget::System, (403, 116), "Process 9"),
                ("queue", PreviewTarget::Router, (403, 116), "Job 20"),
                ("windows", PreviewTarget::Quota(ring.key.clone()), (403, 116), "Group 8"),
            ] {
                let mut state = PreviewState::default();
                state.select(target.clone(), pinned);
                state.point(Some(cursor));
                let frame = |st: &PreviewState| match &target {
                    PreviewTarget::Rate => PreviewCard::rate(&rate, &tokens, &chats, st, &sys, zh),
                    PreviewTarget::System => PreviewCard::system(&long_sys, st, zh),
                    PreviewTarget::Router => PreviewCard::router(&long_queue, "today", st, zh),
                    PreviewTarget::Quota(_) => PreviewCard::quota(
                        &long_quota,
                        long_quota.windows.first(),
                        true,
                        &tokens,
                        None,
                        st,
                        zh,
                    ),
                };
                let first = frame(&state);
                assert!(!first.contains_label(last));
                renderer.present(hwnd, dpi, palette, &first);
                let before = pixels(&renderer);
                let v = first.viewport();
                assert!(state.scroll(999, v.total, v.capacity));
                let end = frame(&state);
                assert_eq!(end.viewport().end(), v.total);
                assert!(end.contains_label(last), "{name} missing last row");
                renderer.present(hwnd, dpi, palette, &end);
                assert!(before != pixels(&renderer));
                if pinned {
                    check_frame(&renderer, &format!("scroll-{name}-{dpi}"));
                }
                assert!(!state.scroll(1, v.total, v.capacity));
                assert!(state.scroll(-999, v.total, v.capacity));
                assert_eq!(state.pinned, pinned);
                assert_eq!(state.offset, 0);
            }
        }
        let quota = |card: &QuotaCard, interaction: &PreviewState| {
            PreviewCard::quota(card, card.windows.first(), true, &tokens, None, interaction, zh)
        };
        let signature = |offset| {
            PreviewCard::rate(&rate, &tokens, &turns, &PreviewState { offset, ..Default::default() }, &sys, zh)
                .signature(640, 428, dpi, palette)
        };
        assert_ne!(signature(0), signature(1));
        assert_eq!(signature(1), signature(usize::MAX));
        for (name, frame) in [
            ("rate", PreviewCard::rate(&rate, &tokens, &turns, &ui, &sys, zh)),
            ("system", PreviewCard::system(&sys, &ui, zh)),
            ("quota", quota(&ring, &ui)),
            ("subscription", quota(&codex, &ui)),
            (
                "subscription-7d",
                quota(&codex, &PreviewState { pointer: Some((380, 272)), pinned: true, ..Default::default() }),
            ),
            ("router", PreviewCard::router(&router, "today", &ui, zh)),
            ("router-lease", PreviewCard::router(&router, "today",
                &PreviewState { pointer: Some((377, 160)), pinned: true, ..Default::default() }, zh)),
        ] {
            let start = std::time::Instant::now();
            renderer.present(hwnd, dpi, palette, &frame);
            eprintln!("{name} at {dpi} dpi {:?}", start.elapsed());
            check_frame(&renderer, &format!("{name}-{dpi}"));
        }
        let hovering = |x, y| PreviewState { pointer: Some((x, y)), pinned: true, ..Default::default() };
        for (kind, frame) in [
            ("subscription", quota(&codex, &hovering(180, 133))),
            ("benefits", quota(&codex, &hovering(231, 321))),
            ("models", PreviewCard::rate(&rate, &tokens, &turns, &hovering(80, 136), &sys, zh)),
            ("history", PreviewCard::rate(&rate, &tokens, &turns, &hovering(156, 191), &sys, zh)),
            ("session", PreviewCard::rate(&rate, &tokens, &turns, &hovering(415, 164), &sys, zh)),
            ("provider", PreviewCard::rate(&rate, &tokens, &turns, &hovering(124, 302), &sys, zh)),
            ("day", PreviewCard::rate(&rate, &tokens, &turns, &hovering(389, 343), &sys, zh)),
            ("metric", PreviewCard::system(&sys, &hovering(140, 139), zh)),
            ("process", PreviewCard::system(&sys, &hovering(422, 156), zh)),
            ("quota", quota(&ring, &hovering(389, 222))),
            ("task", PreviewCard::router(&router, "today", &hovering(377, 108), zh)),
            ("duration", PreviewCard::router(&router, "today", &hovering(55, 213), zh)),
        ] {
            assert_eq!(frame.detail(), kind);
            renderer.present(hwnd, dpi, palette, &frame);
            check_frame(&renderer, &format!("focus-{kind}-{dpi}"));
        }

        for (a, b) in [
            (
                PreviewCard::rate(&rate, &tokens, &turns, &hovering(34, 188), &sys, zh),
                PreviewCard::rate(&rate, &tokens, &turns, &hovering(172, 188), &sys, zh),
            ),
            (quota(&codex, &hovering(380, 113)), quota(&codex, &hovering(380, 267))),
            (
                PreviewCard::system(&sys, &hovering(410, 122), zh),
                PreviewCard::system(&sys, &hovering(411, 199), zh),
            ),
        ] {
            renderer.present(hwnd, dpi, palette, &a);
            renderer.present(hwnd, dpi, palette, &b);
            let incremental = pixels(&renderer);
            renderer.invalidate();
            renderer.present(hwnd, dpi, palette, &b);
            let full = pixels(&renderer);
            let diff = incremental.iter().zip(&full).filter(|(x, y)| x.abs_diff(**y) > 2).count();
            assert_eq!(diff, 0, "{dpi} DPI {:?} clipped vs full redraw", b.detail());
        }
        let full_quota = quota(&codex, &ui);
        renderer.present(hwnd, dpi, palette, &full_quota);
        let expected = pixels(&renderer);
        renderer.present(hwnd, dpi, palette, &PreviewCard::system(&sys, &ui, zh));
        renderer.present(hwnd, dpi, palette, &full_quota);
        assert_eq!(pixels(&renderer).iter().zip(expected).filter(|(a, b)| **a != *b).count(), 0);
        assert!(renderer.recent.len() <= 2);
        renderer.invalidate();
        assert!(renderer.recent.is_empty());
        if std::env::var_os("ZGSTOKENBAR_HOVER_BENCH").is_some() {
            // Fixed trajectory, no PNG encoding or first-frame startup in the timed section.
            for scenario in ["chart", "same-row", "quota", "scroll", "switch"] {
                let mut times = Vec::new();
                let mut repaints = 0;
                for i in 0..104 {
                    let start = std::time::Instant::now();
                    let frame = match scenario {
                        "chart" => PreviewCard::rate(
                            &rate,
                            &tokens,
                            &turns,
                            &hovering(31 + (i % 60) * 4, 191),
                            &sys,
                            zh,
                        ),
                        "same-row" => {
                            PreviewCard::rate(&rate, &tokens, &turns, &hovering(358 + i, 112), &sys, zh)
                        }
                        "scroll" => PreviewCard::rate(
                            &rate, &tokens, &chats,
                            &PreviewState { offset: (i % 6) as usize, ..hovering(46, 270) },
                            &sys, zh,
                        ),
                        "quota" => quota(&ring, &hovering(410, 120 + (i % 3) * 93)),
                        _ if i % 2 == 0 => PreviewCard::rate(&rate, &tokens, &turns, &ui, &sys, zh),
                        _ => PreviewCard::system(&sys, &ui, zh),
                    };
                    let prev = renderer.last_sig;
                    renderer.present(hwnd, dpi, palette, &frame);
                    let micros = start.elapsed().as_micros();
                    if i >= 8 {
                        repaints += usize::from(prev != renderer.last_sig);
                        times.push(micros);
                    }
                }
                if scenario == "same-row" { assert_eq!(repaints, 0); }
                if scenario == "scroll" { assert_eq!(repaints, times.len()); }
                times.sort_unstable();
                eprintln!(
                    "HOVER {scenario} {dpi} redraw={repaints} p50_us={} p95_us={} max_us={}",
                    times[47], times[91], times[95]
                );
            }
        }
        unsafe { DestroyWindow(hwnd).unwrap() };
    }
}

#[test]
fn pin_stays_on_the_same_card_until_an_explicit_switch_or_close() {
    let mut ui = PreviewState::default();
    assert!(ui.select(PreviewTarget::Rate, false));
    assert!(!ui.pinned);
    ui.point(Some((420, 115)));
    ui.click_card();
    assert!(ui.pinned);
    assert!(ui.scroll(2, 8, 4));
    assert!(!ui.select(PreviewTarget::System, false));
    assert_eq!(ui.offset, 2);
    assert!(ui.select(PreviewTarget::Rate, true));
    assert!(!ui.pinned);
    assert!(ui.select(PreviewTarget::Quota("A".into()), true));
    assert_eq!(ui.offset, 0);
    assert!(!ui.select(PreviewTarget::Quota("B".into()), false));
    assert_eq!(ui.target, Some(PreviewTarget::Quota("A".into())));
    assert!(ui.select(PreviewTarget::Router, true));
    assert!(ui.pinned);
    ui.point(PreviewState::logical_point(908, 39, 960, 642));
    assert!(ui.over_close());
    ui.click_card();
    assert_eq!(ui, PreviewState::default());
    assert_eq!(PreviewState::logical_point(320, 214, 320, 214), None);
    assert_eq!(PreviewState::logical_point(160, 107, 320, 214), Some((320, 214)));
}

#[test]
fn wheel_precision_and_provider_positions_are_independent() {
    let mut s = PreviewState::default();
    s.select(PreviewTarget::Rate, false);
    for _ in 0..3 {
        assert_eq!(s.wheel(-30), 0);
    }
    assert_eq!(s.wheel(-30), 1);
    assert_eq!(s.wheel(240), -2);
    assert_eq!(s.wheel(-60), 0);
    assert_eq!(s.wheel(60), 0);
    assert_eq!(s.wheel(60), -1);
    s.scroll(3, 8, 4);
    s.scope(Some("agy".into()));
    assert_eq!(s.offset, 0);
    s.scroll(1, 5, 4);
    s.scope(None);
    assert_eq!(s.offset, 3);
    s.scope(Some("agy".into()));
    assert_eq!(s.offset, 1);
    s.scroll(1, 4, 4);
    assert_eq!(s.offset, 0);
}

#[test]
fn quota_card_separates_account_today_and_renders_100_percent_token_and_usd_estimates() {
    let now = Utc::now();
    let today_local = now.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let mut card: QuotaCard = serde_json::from_value(json!({
        "provider": "codex",
        "key": "codex.acct1",
        "selector": "codex.acct1",
        "active": true,
        "source": "local",
        "label": "Codex · 1",
        "badge": "pro",
        "accent": "#45bfa3",
        "accountHint": "a***@example.com",
        "accountTodayTokens": 831_150_000_i64,
        "accountTodayDate": today_local,
        "accountTodaySource": "local-jsonl",
        "accountLifetimeTokens": 240_800_000_000_i64,
        "capturedAt": now,
        "windows": [{
            "label": "7d",
            "usedPercent": 87.0,
            "resetsAt": now + chrono::Duration::days(6),
            "durationSeconds": 604800,
            "unlimited": false,
            "tokenEstimate": {
                "observedTokens": 855_000_000_i64,
                "observedSpanPercent": 15.0,
                "coversCycleStart": true,
                "currentCapacityTokens": 5_700_000_000_i64,
                "currentCapacityUsd": 11_000.0,
                "averageCapacityTokens": 43_470_000_000_i64,
                "medianCapacityTokens": 3_840_000_000_i64,
                "medianCapacityUsd": 7_596.0,
                "maxCapacityTokens": 43_470_000_000_i64,
                "completedCycles": 7,
                "calibratedCycles": 3,
                "capacityTokensMin": 5_343_750_000_i64,
                "capacityTokensMax": 6_107_142_857_i64,
                "capacityUsdMin": 10_312.5,
                "capacityUsdMax": 11_785.71,
                "preliminary": false,
                "source": "jsonl-closed-bucket"
            }
        }]
    }))
    .unwrap();
    let mut tokens = UnifiedTokenSummary::default();
    tokens.periods.insert(
        "today".into(),
        vec![serde_json::from_value(json!({
            "providerId": "codex",
            "displayName": "Codex",
            "tokens": 2_540_000_000_i64,
            "sharePercent": 100.0,
            "inputTokens": 2_500_000_000_i64,
            "cacheReadTokens": 2_400_000_000_i64,
            "cacheWriteTokens": 0,
            "cacheHitPercent": 96.0,
            "usdEstimate": 1524.0,
            "unpricedTokens": 0
        }))
        .unwrap()],
    );

    let ui = PreviewState::default();
    let frame_zh = PreviewCard::quota(&card, card.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_zh.contains_label("本账号今日"));
    assert!(frame_zh.contains_label(&format!("{} tok", fmt_tokens_short(831_150_000))));
    assert!(frame_zh.contains_label("满额 ≈5.70B"));
    assert!(frame_zh.contains_label("≈$11.0K · 样本15%"));

    // Preliminary 5% closed-bucket estimate renders clearly as 初估.
    let mut prelim_card = card.clone();
    {
        let est = prelim_card.windows[0].token_estimate.as_mut().unwrap();
        est.observed_span_percent = 5.0;
        est.current_capacity_tokens = Some(4_120_000_000);
        est.current_capacity_usd = Some(8_533.0);
        est.preliminary = true;
    }
    let frame_prelim = PreviewCard::quota(&prelim_card, prelim_card.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_prelim.contains_label("初估 ≈4.12B"));
    assert!(frame_prelim.contains_label("≈$8533 · 样本5%"));

    // Historical calibrated median fallback (ignores contaminated 43.47B legacy average!).
    card.windows[0].token_estimate.as_mut().unwrap().current_capacity_tokens = None;
    card.windows[0].token_estimate.as_mut().unwrap().current_capacity_usd = None;
    card.windows[0].token_estimate.as_mut().unwrap().observed_span_percent = 2.0;
    card.windows[0].token_estimate.as_mut().unwrap().observed_tokens = 120_000_000;
    let frame_hist = PreviewCard::quota(&card, card.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_hist.contains_label("历史满额 ≈3.84B"));
    assert!(frame_hist.contains_label("≈$7596 · 中位3轮"));

    if std::env::var_os("ZGSTOKENBAR_PREVIEW_DIR").is_some() {
        let (w, h) = PreviewRenderer::unified_logical_size();
        let mut renderer = PreviewRenderer::new().unwrap();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                w * 144 / 96,
                h * 144 / 96,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        renderer.warm(hwnd);
        renderer.present(hwnd, 144, "midnight", &frame_zh);
        check_frame(&renderer, "quota-account-estimate-zh-144");
        renderer.present(hwnd, 144, "midnight", &frame_prelim);
        check_frame(&renderer, "quota-account-prelim-zh-144");
        renderer.present(hwnd, 144, "midnight", &frame_hist);
        check_frame(&renderer, "quota-account-history-zh-144");
        unsafe { DestroyWindow(hwnd).unwrap() };
    }

    // Legacy PT/UTC cached accountTodayTokens without `local-jsonl` source falls back cleanly to platform today.
    card.account_today_source = None;
    let frame_plat = PreviewCard::quota(&card, card.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_plat.contains_label("本平台今日"));
    assert!(frame_plat.contains_label("2.54B tok"));

    // Multi-device partial reading WITH clean historical median MUST keep the clean median (matching preview_status).
    let mut multi_with_med = card.clone();
    {
        let est = multi_with_med.windows[0].token_estimate.as_mut().unwrap();
        est.current_capacity_tokens = Some(2_000_000_000);
        est.current_capacity_usd = Some(3_800.0);
        est.median_capacity_tokens = Some(3_840_000_000);
        est.median_capacity_usd = Some(7_596.0);
        est.multi_device_partial = true;
        est.local_coverage_percent = Some(45);
    }
    let frame_multi_med =
        PreviewCard::quota(&multi_with_med, multi_with_med.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_multi_med.contains_label("历史满额 ≈3.84B"));
    assert!(frame_multi_med.contains_label("≈$7596 · 中位3轮·多端"));
    assert!(!frame_multi_med.contains_label("2.00B"));

    // Unpriced multi-device estimate WITHOUT clean median shows amber `本机估` + `多端45%`,
    // and `local_coverage_percent = None` shows `多端` without fabricating `0%`!
    let mut multi_unpriced = card.clone();
    {
        let est = multi_unpriced.windows[0].token_estimate.as_mut().unwrap();
        est.current_capacity_tokens = Some(2_000_000_000);
        est.current_capacity_usd = None;
        est.median_capacity_tokens = None;
        est.median_capacity_usd = None;
        est.multi_device_partial = true;
        est.local_coverage_percent = Some(45);
    }
    let frame_multi =
        PreviewCard::quota(&multi_unpriced, multi_unpriced.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_multi.contains_label("本机估 ≈2.00B"));
    assert!(frame_multi.contains_label("多端45%"));

    multi_unpriced.windows[0].token_estimate.as_mut().unwrap().local_coverage_percent = None;
    let frame_multi_none =
        PreviewCard::quota(&multi_unpriced, multi_unpriced.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_multi_none.contains_label("本机估 ≈2.00B"));
    assert!(frame_multi_none.contains_label("多端"));
    assert!(!frame_multi_none.contains_label("0%"));

    let mut volatile = card.clone();
    {
        let est = volatile.windows[0].token_estimate.as_mut().unwrap();
        est.current_capacity_tokens = None;
        est.current_capacity_usd = None;
        est.median_capacity_tokens = None;
        est.median_capacity_usd = None;
        est.observed_span_percent = 18.0;
        est.multi_device_partial = false;
    }
    let frame_vol =
        PreviewCard::quota(&volatile, volatile.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_vol.contains_label("波动待稳 (18%)"));

    // Per-model pure-bucket Token averages + cross-model USD baseline band on single-window Codex cards.
    let mut avg_card = card.clone();
    {
        let est = avg_card.windows[0].token_estimate.as_mut().unwrap();
        est.current_capacity_tokens = Some(4_880_000_000);
        est.current_capacity_usd = Some(9_686.0);
        est.observed_span_percent = 31.0;
        est.calibrated_average_usd = Some(9_700.0);
        est.calibrated_cycles = 2;
        est.plan_baseline = Some(zgs_core::providers::quota_tokens::PlanQuotaBaseline {
            plan: "pro".into(),
            cycles: 9,
            accounts: 4,
            average_capacity_usd: Some(9_690.0),
            median_capacity_usd: Some(9_684.0),
            models: vec![
                zgs_core::providers::quota_tokens::PlanModelBaseline {
                    model: "gpt-6.3-astra".into(),
                    cycles: 9,
                    accounts: 4,
                    average_capacity_tokens: Some(4_860_000_000),
                    median_capacity_tokens: Some(4_850_000_000),
                    average_capacity_usd: Some(9_690.0),
                    median_capacity_usd: Some(9_684.0),
                },
                zgs_core::providers::quota_tokens::PlanModelBaseline {
                    model: "gpt-6.3-astra@priority".into(),
                    cycles: 2,
                    accounts: 1,
                    average_capacity_tokens: Some(2_400_000_000),
                    median_capacity_tokens: Some(2_400_000_000),
                    average_capacity_usd: Some(9_600.0),
                    median_capacity_usd: Some(9_600.0),
                },
            ],
        });
    }
    let frame_avg_zh =
        PreviewCard::quota(&avg_card, avg_card.windows.first(), true, &tokens, None, &ui, true);
    assert!(frame_avg_zh.contains_label("同档均值 · Pro"));
    assert!(frame_avg_zh.contains_label("9轮 · 4号"));
    assert!(frame_avg_zh.contains_label("USD 均 ≈$9690"));
    assert!(frame_avg_zh.contains_label("Astra 均 ≈4.86B"));
    assert!(frame_avg_zh.contains_label("Astra·快 均 ≈2.40B"));

    let frame_avg_en =
        PreviewCard::quota(&avg_card, avg_card.windows.first(), true, &tokens, None, &ui, false);
    assert!(frame_avg_en.contains_label("Pro avg baseline"));
    assert!(frame_avg_en.contains_label("USD avg ≈$9690"));
    assert!(frame_avg_en.contains_label("Astra·fast avg ≈2.40B"));

    // Multi-window (5h + 7d) Codex card also renders calibrated averages band cleanly below both rows!
    let mut multi_win_codex = avg_card.clone();
    multi_win_codex.windows.insert(
        0,
        QuotaWindow {
            label: "5h".into(),
            used_percent: Some(12.0),
            resets_at: Some(now + chrono::Duration::hours(3)),
            duration_seconds: 18_000,
            unlimited: false,
            previous_reset: Some(PreviousResetInfo {
                remaining_percent: 34.5,
                captured_at: now - chrono::Duration::hours(2),
            }),
            pace_hint: None,
            pace: None,
            token_estimate: None,
        },
    );
    let multi_zh = PreviewCard::quota(
        &multi_win_codex,
        multi_win_codex.windows.get(1),
        true,
        &tokens,
        None,
        &ui,
        true,
    );
    assert!(multi_zh.contains_label("5h"));
    assert!(multi_zh.contains_label("7d  ·  主窗口"));
    assert!(multi_zh.contains_label("同档均值 · Pro"));
    assert!(multi_zh.contains_label("USD 均 ≈$9690"));
    assert!(multi_zh.contains_label("Astra 均 ≈4.86B"));
    assert!(multi_zh.contains_label("Astra·快 均 ≈2.40B"));
    let multi_en = PreviewCard::quota(
        &multi_win_codex,
        multi_win_codex.windows.get(1),
        true,
        &tokens,
        None,
        &ui,
        false,
    );
    assert!(multi_en.contains_label("Pro avg baseline"));
    assert!(multi_en.contains_label("USD avg ≈$9690"));
    assert!(multi_en.contains_label("Astra·fast avg ≈2.40B"));

    // Verify 2-window Codex calibrated averages band renders & redraws cleanly at 96 & 144 DPI.
    let multi_hover = PreviewCard::quota(
        &multi_win_codex,
        multi_win_codex.windows.get(1),
        true,
        &tokens,
        None,
        &PreviewState { pointer: Some((380, 358)), pinned: true, ..Default::default() },
        true,
    );
    let (w, h) = PreviewRenderer::unified_logical_size();
    let mut renderer = PreviewRenderer::new().unwrap();
    for dpi in [96u32, 144] {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                w * dpi as i32 / 96,
                h * dpi as i32 / 96,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        renderer.warm(hwnd);
        renderer.present(hwnd, dpi, "midnight", &multi_zh);
        renderer.present(hwnd, dpi, "midnight", &multi_hover);
        let inc = pixels(&renderer);
        renderer.invalidate();
        renderer.present(hwnd, dpi, "midnight", &multi_hover);
        let full = pixels(&renderer);
        let diff = inc.iter().zip(&full).filter(|(a, b)| a.abs_diff(**b) > 2).count();
        assert_eq!(diff, 0, "{dpi} DPI 2-row Codex averages band clipped vs full redraw");
        unsafe { DestroyWindow(hwnd).unwrap() };
    }
}

#[test]
fn rate_card_renders_active_model_pills_overflow_and_provider_scope() {
    use zgs_core::rate::{ActiveModelCount, ProviderRateShare};

    let now = Utc::now();
    let tokens = UnifiedTokenSummary::default();
    let sys = SystemMetricsSnapshot::default();
    let mut rate = LiveOutputRate {
        captured_at: now,
        total_tok_s: Some(412.5),
        measured_tok_s: 210.0,
        estimated_tok_s: 202.5,
        window_seconds: 30,
        generating_count: 10,
        tools_count: 2,
        active_session_count: 12,
        sparkline_60s: vec![412.5; 60],
        active_models: vec![
            ActiveModelCount { label: "Astra".into(), provider_id: "codex".into(), count: 5, generating: 4, tools: 1, pending: false },
            ActiveModelCount { label: "Neon".into(), provider_id: "agy".into(), count: 3, generating: 3, tools: 0, pending: false },
            ActiveModelCount { label: "Carbon".into(), provider_id: "agy".into(), count: 2, generating: 2, tools: 0, pending: false },
            ActiveModelCount { label: "Hydrogen".into(), provider_id: "agy".into(), count: 1, generating: 1, tools: 0, pending: false },
            ActiveModelCount { label: "Opus".into(), provider_id: "claude".into(), count: 1, generating: 0, tools: 1, pending: false },
        ],
        providers: vec![
            ProviderRateShare {
                provider_id: "codex".into(),
                display_name: "Codex".into(),
                window_tok_s: 220.0,
                confirmed_tok_s: 120.0,
                estimated_tok_s: 100.0,
                last_response_tok_s: Some(65.0),
                share_percent: 53.3,
                generating: 4,
                tools: 1,
                latest_at: Some(now),
                sparkline_60s: vec![220.0; 60],
                active_models: vec![ActiveModelCount {
                    label: "Astra".into(),
                    provider_id: "codex".into(),
                    count: 5,
                    generating: 4,
                    tools: 1,
                    pending: false,
                }],
            },
            ProviderRateShare {
                provider_id: "agy".into(),
                display_name: "AGY".into(),
                window_tok_s: 192.5,
                confirmed_tok_s: 90.0,
                estimated_tok_s: 102.5,
                last_response_tok_s: Some(72.0),
                share_percent: 46.7,
                generating: 6,
                tools: 0,
                latest_at: Some(now),
                sparkline_60s: vec![192.5; 60],
                active_models: vec![
                    ActiveModelCount { label: "Neon".into(), provider_id: "agy".into(), count: 3, generating: 3, tools: 0, pending: false },
                    ActiveModelCount { label: "Carbon".into(), provider_id: "agy".into(), count: 2, generating: 2, tools: 0, pending: false },
                    ActiveModelCount { label: "Hydrogen".into(), provider_id: "agy".into(), count: 1, generating: 1, tools: 0, pending: false },
                ],
            },
        ],
        ..Default::default()
    };

    let overview = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, true);
    assert!(overview.contains_label("Astra ×5"));
    assert!(overview.contains_label("Neon ×3"));
    assert!(overview.contains_label("Carbon ×2"));
    assert!(overview.contains_label("+2"));

    let hovered = PreviewCard::rate(
        &rate,
        &tokens,
        &[],
        &PreviewState { pointer: Some((80, 136)), pinned: true, ..Default::default() },
        &sys,
        true,
    );
    assert_eq!(hovered.detail(), "models");
    assert!(hovered.contains_label(
        "进行中模型 (12)   ·   Astra ×5 (生成4/工具1)    Neon ×3    Carbon ×2    Hydrogen ×1    Opus ×1 (工具)"
    ));

    // Hovering AGY provider row scopes the active model pills strictly to AGY.
    let scoped = PreviewCard::rate(
        &rate,
        &tokens,
        &[],
        &PreviewState { pointer: Some((80, 302)), pinned: true, ..Default::default() },
        &sys,
        true,
    );
    assert_eq!(scoped.detail(), "provider");
    assert!(scoped.contains_label("Neon ×3"));
    assert!(scoped.contains_label("Carbon ×2"));
    assert!(!scoped.contains_label("Astra ×5"));

    // Empty state renders a clean placeholder without shifting the chart.
    rate.active_models.clear();
    let idle = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, true);
    assert!(idle.contains_label("进行中模型  ·  暂无"));
    let idle_en = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, false);
    assert!(idle_en.contains_label("Active models  ·  None"));

    // Pending (unknown model) sessions render muted "待识别" / "Pending" pills and keep platform
    // attribution in the hover inspect bar instead of masquerading as a model named "AGY".
    rate.active_models = vec![
        ActiveModelCount { label: "Neon".into(), provider_id: "agy".into(), count: 4, generating: 4, tools: 0, pending: false },
        ActiveModelCount { label: "Pending".into(), provider_id: "agy".into(), count: 3, generating: 2, tools: 1, pending: true },
    ];
    rate.providers[1].active_models = vec![
        ActiveModelCount { label: "Neon".into(), provider_id: "agy".into(), count: 4, generating: 4, tools: 0, pending: false },
        ActiveModelCount { label: "Pending".into(), provider_id: "agy".into(), count: 2, generating: 2, tools: 0, pending: true },
    ];
    rate.providers.push(ProviderRateShare {
        provider_id: "claude".into(),
        display_name: "Claude".into(),
        window_tok_s: 10.0,
        confirmed_tok_s: 0.0,
        estimated_tok_s: 10.0,
        last_response_tok_s: None,
        share_percent: 2.0,
        generating: 0,
        tools: 1,
        latest_at: Some(now),
        sparkline_60s: vec![10.0; 60],
        active_models: vec![ActiveModelCount {
            label: "Pending".into(),
            provider_id: "claude".into(),
            count: 1,
            generating: 0,
            tools: 1,
            pending: true,
        }],
    });
    let pending_zh = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, true);
    assert!(pending_zh.contains_label("Neon ×4"));
    assert!(pending_zh.contains_label("待识别 ×3"));
    assert!(!pending_zh.contains_label("AGY ×2"));
    let pending_en = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, false);
    assert!(pending_en.contains_label("Pending ×3"));

    let pending_hover = PreviewCard::rate(
        &rate,
        &tokens,
        &[],
        &PreviewState { pointer: Some((80, 136)), pinned: true, ..Default::default() },
        &sys,
        true,
    );
    assert_eq!(pending_hover.detail(), "models");
    assert!(pending_hover.contains_label("进行中模型 (7)   ·   Neon ×4    待识别 ×3 (AGY 2/Claude 1·生成2/工具1)"));
}

#[test]
fn four_window_agy_quota_card_renders_depletion_pace_and_clean_incremental_redraw() {
    let now = Utc::now();
    let mut agy: QuotaCard = serde_json::from_value(json!({
        "provider": "antigravity",
        "key": "cockpit:antigravity:ultra-4win",
        "active": true,
        "source": "cockpit-cache",
        "label": "a***@gmail.com",
        "badge": "Google AI Ultra",
        "accountHint": "a***@gmail.com",
        "accent": "#739df5",
        "capturedAt": now - chrono::Duration::minutes(2),
        "windows": []
    }))
    .unwrap();
    agy.windows = vec![
        QuotaWindow {
            label: "Gemini · 7d".into(),
            used_percent: Some(24.0),
            resets_at: Some(now + chrono::Duration::days(3)),
            duration_seconds: 604_800,
            unlimited: false,
            previous_reset: None,
            pace_hint: Some("按当前节奏约 17.7h 耗尽".into()),
            pace: Some(PaceInfo {
                status: "warning".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(17.7),
                label_zh: "按当前节奏约 17.7h 耗尽".into(),
                label_en: "~17.7h to empty".into(),
            }),
            token_estimate: None,
        },
        QuotaWindow {
            label: "Gemini · 5h".into(),
            used_percent: Some(93.0),
            resets_at: Some(now + chrono::Duration::hours(2)),
            duration_seconds: 18_000,
            unlimited: false,
            previous_reset: None,
            pace_hint: Some("按当前节奏约 16m 耗尽".into()),
            pace: Some(PaceInfo {
                status: "warning".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(16.0 / 60.0),
                label_zh: "按当前节奏约 16m 耗尽".into(),
                label_en: "~16m to empty".into(),
            }),
            token_estimate: None,
        },
        QuotaWindow {
            label: "Claude/GPT · 7d".into(),
            used_percent: Some(73.0),
            resets_at: Some(now + chrono::Duration::days(2)),
            duration_seconds: 604_800,
            unlimited: false,
            previous_reset: None,
            pace_hint: Some("按当前节奏约 43.6h 耗尽".into()),
            pace: Some(PaceInfo {
                status: "warning".into(),
                projected_remaining_percent: Some(0.0),
                hours_to_empty: Some(43.6),
                label_zh: "按当前节奏约 43.6h 耗尽".into(),
                label_en: "~43.6h to empty".into(),
            }),
            token_estimate: None,
        },
        QuotaWindow {
            label: "Claude/GPT · 5h".into(),
            used_percent: Some(0.0),
            resets_at: None,
            duration_seconds: 18_000,
            unlimited: false,
            previous_reset: None,
            pace_hint: None,
            pace: None,
            token_estimate: None,
        },
    ];
    let mut tokens = UnifiedTokenSummary::default();
    tokens.periods.insert(
        "today".into(),
        vec![serde_json::from_value(json!({
            "providerId": "agy",
            "displayName": "AGY",
            "tokens": 642_000_000_i64,
            "sharePercent": 100.0,
            "inputTokens": 500_000_000_i64,
            "cacheReadTokens": 420_000_000_i64,
            "cacheWriteTokens": 0_i64,
            "cacheHitPercent": 84.0
        }))
        .unwrap()],
    );

    let frame = PreviewCard::quota(
        &agy,
        agy.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        true,
    );
    // All 4 rows render their pace/depletion forecast even when rows == 4!
    assert!(frame.contains_label("Antigravity"));
    assert!(frame.contains_label("Ultra"));
    assert!(!frame.contains_label("Google AI Ultra"));
    assert!(frame.contains_label("按当前节奏约 17.7h 耗尽"));
    assert!(frame.contains_label("按当前节奏约 16m 耗尽"));
    assert!(frame.contains_label("按当前节奏约 43.6h 耗尽"));
    assert!(frame.contains_label("尚未触发本轮周期"));
    assert!(frame.contains_label("已用 0% · 满额待用"));
    // Left summary panel shows compact depletion ETA for the active primary window.
    assert!(frame.contains_label("消耗预计"));
    assert!(frame.contains_label("约 17.7h 耗尽"));

    // Long window names (e.g. `Claude and GPT models · 7d`) are shortened so the percentage is never clipped!
    let mut long_name_agy = agy.clone();
    long_name_agy.badge = Some("g1-ultra-tier".into());
    long_name_agy.windows[2].label = "Claude and GPT models · 7d".into();
    long_name_agy.windows[2].used_percent = Some(96.0);
    let long_frame = PreviewCard::quota(
        &long_name_agy,
        long_name_agy.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        true,
    );
    assert!(long_frame.contains_label("Ultra"));
    assert!(long_frame.contains_label("Claude/GPT · 7d  4%"));

    // Hovering row 2 (`Claude/GPT · 7d`) updates left summary & shows full pace text in bottom inspect bar.
    let hovered_row2 = PreviewCard::quota(
        &agy,
        agy.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState { pointer: Some((400, 250)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(hovered_row2.detail(), "quota");
    assert!(hovered_row2.contains_label("约 43.6h 耗尽"));
    assert!(!hovered_row2.contains_label("预计余 0%"));

    // 4-window AGY card with previousReset renders per-row badges + left summary + hover timestamp in ZH & EN!
    let prev_ts = now - chrono::Duration::hours(3);
    let prev_stamp = prev_ts.with_timezone(&Local).format("%m/%d %H:%M").to_string();
    let mut agy_prev = agy.clone();
    agy_prev.windows[0].previous_reset = Some(PreviousResetInfo {
        remaining_percent: 45.92,
        captured_at: prev_ts,
    });
    agy_prev.windows[2].previous_reset = Some(PreviousResetInfo {
        remaining_percent: 0.0,
        captured_at: prev_ts,
    });
    let agy_prev_zh = PreviewCard::quota(
        &agy_prev,
        agy_prev.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        true,
    );
    assert!(agy_prev_zh.contains_label("上轮余 45.9%"));
    assert!(agy_prev_zh.contains_label("上轮余 0%"));
    assert!(agy_prev_zh.contains_label("上轮剩余"));

    let agy_prev_en = PreviewCard::quota(
        &agy_prev,
        agy_prev.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        false,
    );
    assert!(agy_prev_en.contains_label("Prev 45.9%"));
    assert!(agy_prev_en.contains_label("Prev 0%"));
    assert!(agy_prev_en.contains_label("Prev. left"));

    // 3-window AGY card also renders per-row previousReset badges cleanly in ZH & EN!
    let mut agy_3win = agy_prev.clone();
    agy_3win.windows.pop();
    let agy_3win_zh = PreviewCard::quota(
        &agy_3win,
        agy_3win.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        true,
    );
    assert!(agy_3win_zh.contains_label("上轮余 45.9%"));
    assert!(agy_3win_zh.contains_label("上轮余 0%"));
    let agy_3win_en = PreviewCard::quota(
        &agy_3win,
        agy_3win.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState::default(),
        false,
    );
    assert!(agy_3win_en.contains_label("Prev 45.9%"));
    assert!(agy_3win_en.contains_label("Prev 0%"));

    let agy_prev_hover = PreviewCard::quota(
        &agy_prev,
        agy_prev.windows.first(),
        true,
        &tokens,
        None,
        &PreviewState { pointer: Some((400, 120)), pinned: true, ..Default::default() },
        true,
    );
    assert_eq!(agy_prev_hover.detail(), "quota");
    assert!(
        agy_prev_hover.contains_text(&format!("上轮余 45.9% ({prev_stamp})")),
        "hover inspect footer must include previousReset percentage and captured timestamp"
    );

    // Verify Direct2D rendering & clipped incremental redraw across 4-row AGY card.
    let (w, h) = PreviewRenderer::unified_logical_size();
    let mut renderer = PreviewRenderer::new().unwrap();
    for dpi in [96u32, 144] {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                w * dpi as i32 / 96,
                h * dpi as i32 / 96,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        renderer.warm(hwnd);
        renderer.present(hwnd, dpi, "midnight", &frame);
        check_frame(&renderer, &format!("agy-4win-{dpi}"));
        renderer.present(hwnd, dpi, "midnight", &hovered_row2);
        let incremental = pixels(&renderer);
        renderer.invalidate();
        renderer.present(hwnd, dpi, "midnight", &hovered_row2);
        let full = pixels(&renderer);
        let diff = incremental.iter().zip(&full).filter(|(x, y)| x.abs_diff(**y) > 2).count();
        assert_eq!(diff, 0, "{dpi} DPI 4-row AGY clipped vs full redraw");
        check_frame(&renderer, &format!("agy-4win-hover-{dpi}"));

        // Also verify 4-window AGY with previousReset badges renders & redraws cleanly at 96 & 144 DPI.
        renderer.present(hwnd, dpi, "midnight", &agy_prev_zh);
        renderer.present(hwnd, dpi, "midnight", &agy_prev_hover);
        let prev_inc = pixels(&renderer);
        renderer.invalidate();
        renderer.present(hwnd, dpi, "midnight", &agy_prev_hover);
        let prev_full = pixels(&renderer);
        let prev_diff = prev_inc.iter().zip(&prev_full).filter(|(x, y)| x.abs_diff(**y) > 2).count();
        assert_eq!(prev_diff, 0, "{dpi} DPI 4-row AGY previousReset clipped vs full redraw");
        unsafe { DestroyWindow(hwnd).unwrap() };
    }
}

#[test]
fn rate_card_merges_hovered_day_total_and_providers_into_activity_panel() {
    use std::collections::BTreeMap;

    let now = Utc::now();
    let rate = LiveOutputRate {
        captured_at: now,
        total_tok_s: Some(142.8),
        window_seconds: 30,
        measured_tok_s: 90.0,
        estimated_tok_s: 52.8,
        latest_response_at: Some(now - chrono::Duration::seconds(3)),
        generating_count: 2,
        tools_count: 1,
        active_session_count: 3,
        sparkline_60s: vec![120.0; 60],
        ..Default::default()
    };
    let sys = SystemMetricsSnapshot::default();
    let mut tokens = UnifiedTokenSummary {
        today_total: 4_810_000_000,
        all_time_total: 1_198_964_568_041,
        day_average_84d: 3_560_000_000,
        week_average_12w: 24_920_000_000,
        today_usd_estimate: Some(128.4),
        ..Default::default()
    };
    tokens.heatmap_84d = (0..84)
        .map(|i| HeatmapDay {
            date: (now - chrono::Duration::days(83 - i)).date_naive().to_string(),
            total: 1_200_000_000,
            by_provider: BTreeMap::new(),
        })
        .collect();

    // Target cell i=25 -> j=58 -> x = 321 + 58/7*9 = 393, y = 316 + 58%7*8 = 332 (hit center 396, 335).
    // Note `days` reverses `heatmap_84d`, so i=25 corresponds to index 83-25 = 58.
    let target_idx = 58;
    let target_date = tokens.heatmap_84d[target_idx].date.clone();
    let short_date = target_date.get(5..).unwrap_or(&target_date).to_string();

    // Case 1: 4 providers -> 2x2 grid + prominent formatted total beside heatmap.
    tokens.heatmap_84d[target_idx] = HeatmapDay {
        date: target_date.clone(),
        total: 4_812_390_123,
        by_provider: BTreeMap::from([
            ("codex".into(), 3_120_000_000),
            ("agy".into(), 1_450_000_000),
            ("claude".into(), 182_390_123),
            ("grok".into(), 60_000_000),
        ]),
    };
    let hover = PreviewState { pointer: Some((396, 335)), pinned: true, ..Default::default() };
    let frame_4 = PreviewCard::rate(&rate, &tokens, &[], &hover, &sys, true);
    assert_eq!(frame_4.detail(), "day");
    assert!(frame_4.contains_label(&format!("{short_date} 总计")));
    assert!(frame_4.contains_label("4.81B"));
    assert!(frame_4.contains_label("Codex"));
    assert!(frame_4.contains_label("3.12B"));
    assert!(frame_4.contains_label("AGY"));
    assert!(frame_4.contains_label("1.45B"));
    assert!(frame_4.contains_label("Claude"));
    assert!(frame_4.contains_label("Grok"));
    // Idle rows (`今日 / 日均 / 累计`) are replaced cleanly in-place while hovering a day.
    assert!(!frame_4.contains_label("日均"));

    // Case 2: 2 providers -> spacious 2-row list beside heatmap.
    tokens.heatmap_84d[target_idx].by_provider = BTreeMap::from([
        ("codex".into(), 3_120_000_000),
        ("agy".into(), 1_692_390_123),
    ]);
    let frame_2 = PreviewCard::rate(&rate, &tokens, &[], &hover, &sys, true);
    assert!(frame_2.contains_label(&format!("{short_date} 总计")));
    assert!(frame_2.contains_label("4.81B"));
    assert!(frame_2.contains_label("1.69B"));

    // Case 3: 0 tokens day -> clean empty state.
    tokens.heatmap_84d[target_idx].total = 0;
    tokens.heatmap_84d[target_idx].by_provider.clear();
    let frame_0 = PreviewCard::rate(&rate, &tokens, &[], &hover, &sys, true);
    assert!(frame_0.contains_label("当日无用量记录"));

    // Case 4: 5+ providers -> top 3 + `+2项` overflow slot summing remaining providers.
    tokens.heatmap_84d[target_idx] = HeatmapDay {
        date: target_date.clone(),
        total: 5_000_000_000,
        by_provider: BTreeMap::from([
            ("codex".into(), 3_000_000_000),
            ("agy".into(), 1_200_000_000),
            ("claude".into(), 500_000_000),
            ("grok".into(), 200_000_000),
            ("opencode".into(), 100_000_000),
        ]),
    };
    let frame_5 = PreviewCard::rate(&rate, &tokens, &[], &hover, &sys, true);
    assert!(frame_5.contains_label("+2项"));
    assert!(frame_5.contains_label("300.0M"));

    // Visual render & incremental redraw check.
    let (w, h) = PreviewRenderer::unified_logical_size();
    let mut renderer = PreviewRenderer::new().unwrap();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            w * 144 / 96,
            h * 144 / 96,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    renderer.warm(hwnd);
    let idle = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, true);
    renderer.present(hwnd, 144, "midnight", &idle);
    renderer.present(hwnd, 144, "midnight", &frame_4);
    let inc = pixels(&renderer);
    renderer.invalidate();
    renderer.present(hwnd, 144, "midnight", &frame_4);
    let full = pixels(&renderer);
    assert_eq!(inc.iter().zip(&full).filter(|(a, b)| a.abs_diff(**b) > 2).count(), 0);
    check_frame(&renderer, "rate-day-4prov-144");
    renderer.present(hwnd, 144, "midnight", &frame_2);
    check_frame(&renderer, "rate-day-2prov-144");
    renderer.present(hwnd, 144, "midnight", &frame_0);
    check_frame(&renderer, "rate-day-0prov-144");
    unsafe { DestroyWindow(hwnd).unwrap() };
}

#[test]
fn hover_preview_192dpi_atomic_present_warm_isolation_and_failure_recovery() {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let now = Utc::now();
    let rate = LiveOutputRate {
        captured_at: now,
        total_tok_s: Some(214.6),
        window_seconds: 30,
        measured_tok_s: 150.0,
        estimated_tok_s: 64.6,
        latest_response_at: Some(now - chrono::Duration::seconds(2)),
        generating_count: 2,
        tools_count: 1,
        active_session_count: 3,
        sparkline_60s: (0..60).map(|i| 40.0 + (i as f64) * 2.9).collect(),
        ..Default::default()
    };
    let tokens = UnifiedTokenSummary {
        today_total: 120_000_000,
        all_time_total: 2_400_000_000,
        day_average_84d: 85_000_000,
        week_average_12w: 595_000_000,
        ..Default::default()
    };
    let sys = SystemMetricsSnapshot {
        captured_at: now,
        logical_cpus: 32,
        cpu_percent: Some(22.0),
        memory_percent: Some(48.0),
        memory_used_bytes: 30 << 30,
        memory_total_bytes: 64 << 30,
        net_rx_bps: Some(1_250_000.0),
        net_tx_bps: Some(320_000.0),
        net_interfaces: 2,
        ..Default::default()
    };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    crate::webview::disable_dwm_transitions(hwnd);

    let mut renderer = PreviewRenderer::new().unwrap();
    // 1) Pre-warming initializes D2D target & icons offscreen WITHOUT committing a layered bitmap
    //    or mutating the hidden preview window's bounds.
    renderer.warm(hwnd);
    assert!(renderer.rt.is_some(), "warm must initialize D2D render target");
    assert!(!renderer.icons.is_empty(), "warm must preload provider icons");
    assert_eq!(renderer.last_sig, 0, "warm must not retain a presented frame signature");
    assert_eq!(renderer.surface.width, 0, "warm must release its scratch DIB");
    let mut rc_warm = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc_warm).unwrap() };
    assert_eq!(
        (rc_warm.left, rc_warm.top, rc_warm.right - rc_warm.left, rc_warm.bottom - rc_warm.top),
        (0, 0, 1, 1),
        "warm must not touch preview HWND position/size via UpdateLayeredWindow"
    );

    // 2) Atomic 192 DPI (200% scaling, 1280x856 = 4.38 MiB DIB) present_at sets both bounds and bitmap.
    let (lw, lh) = PreviewRenderer::unified_logical_size();
    let (pw, ph) = (lw * 2, lh * 2);
    let frame_a = PreviewCard::rate(&rate, &tokens, &[], &PreviewState::default(), &sys, true);
    assert!(
        renderer.present_at(hwnd, (120, 80, pw, ph), 192, "midnight", &frame_a),
        "192 DPI present_at must succeed"
    );
    let mut rc_shown = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc_shown).unwrap() };
    assert_eq!(
        (rc_shown.left, rc_shown.top, rc_shown.right - rc_shown.left, rc_shown.bottom - rc_shown.top),
        (120, 80, pw, ph),
        "UpdateLayeredWindow must atomically apply destination position and 192 DPI size"
    );
    check_frame(&renderer, "rate-atomic-192");

    // 3) Moving to a new screen position with identical frame signature atomically updates HWND rect.
    let sig_before_move = renderer.last_sig;
    assert!(renderer.present_at(hwnd, (180, 60, pw, ph), 192, "midnight", &frame_a));
    assert_eq!(renderer.last_sig, sig_before_move);
    let mut rc_moved = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc_moved).unwrap() };
    assert_eq!(
        (rc_moved.left, rc_moved.top, rc_moved.right - rc_moved.left, rc_moved.bottom - rc_moved.top),
        (180, 60, pw, ph)
    );

    // 4) Incremental dirty repaint at 192 DPI matches full repaint pixel-for-pixel.
    let frame_b = PreviewCard::rate(
        &rate,
        &tokens,
        &[],
        &PreviewState { pointer: Some((156, 191)), pinned: true, ..Default::default() },
        &sys,
        true,
    );
    assert!(renderer.present_at(hwnd, (180, 60, pw, ph), 192, "midnight", &frame_b));
    let inc = pixels(&renderer);
    renderer.reset_render_target();
    assert!(renderer.rt.is_none());
    assert_eq!(renderer.surface.width, 0);
    assert!(renderer.present_at(hwnd, (180, 60, pw, ph), 192, "midnight", &frame_b));
    let full = pixels(&renderer);
    assert_eq!(
        inc.iter().zip(&full).filter(|(a, b)| a.abs_diff(**b) > 2).count(),
        0,
        "192 DPI incremental dirty repaint and post-reset recovery must match full repaint"
    );

    // 5) Presenting to an invalid HWND returns false cleanly and clears stale cache state.
    assert!(!renderer.present_at(HWND::default(), (0, 0, pw, ph), 192, "midnight", &frame_b));
    assert_eq!(renderer.last_sig, 0);
    assert!(renderer.previous.is_none());

    unsafe { DestroyWindow(hwnd).unwrap() };
}

#[test]
fn quota_card_renders_official_reset_forecast_and_hover_details() {
    let now = Utc::now();
    let card: QuotaCard = serde_json::from_value(json!({
        "provider": "codex",
        "key": "codex.forecast.test",
        "active": true,
        "source": "api",
        "label": "Codex · Pro",
        "badge": "Pro",
        "accent": "#45bfa3",
        "capturedAt": now,
        "windows": [{
            "label": "5h",
            "usedPercent": 22.0,
            "resetsAt": now + chrono::Duration::hours(3),
            "durationSeconds": 18000
        }]
    }))
    .unwrap();
    let forecast = zgs_core::reset_forecast::ProviderResetForecast {
        provider: "codex".into(),
        product: "Codex".into(),
        status: "imminent".into(),
        active_forecast: Some(zgs_core::reset_forecast::ResetForecastEvent {
            event_id: "2137714741552595054".into(),
            signal: "imminent".into(),
            announced_at: Some(now - chrono::Duration::hours(2)),
            expected_at: Some(now + chrono::Duration::hours(14)),
            eta_text: Some("明天".into()),
            original_text: "@mgeorgi We will reset again tomorrow".into(),
            summary_zh: "官方称明天将再次重置额度。".into(),
            summary_en: "Official reset scheduled tomorrow.".into(),
            source: "deepseek+reset-archive".into(),
            via: Some("NextReset".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let tokens = UnifiedTokenSummary::default();
    let ui_hover = PreviewState { pointer: Some((120, 299)), pinned: true, ..Default::default() };

    let zh_card = PreviewCard::quota_with_forecast(
        &card,
        card.windows.first(),
        true,
        &tokens,
        None,
        Some(&forecast),
        &ui_hover,
        true,
    );
    let (tz_short_zh, tz_full_zh) = zgs_core::reset_forecast::local_tz_labels(Local::now(), true);
    let (tz_short_en, _) = zgs_core::reset_forecast::local_tz_labels(Local::now(), false);

    assert!(zh_card.contains_label("官方预告"), "missing zh forecast label");
    assert!(
        zh_card.contains_text(&format!("约 {tz_short_zh}")) && zh_card.contains_text("前"),
        "fuzzy tomorrow forecast must label approximate local/Beijing window"
    );
    assert_eq!(zh_card.detail(), "benefits");
    assert!(
        zh_card.contains_text(&format!("大致 {tz_full_zh}"))
            && zh_card.contains_text("未定具体钟点")
            && zh_card.contains_text("官方称明天将再次重置额度"),
        "hovering fuzzy forecast row must show Beijing/local timezone, approximate phrasing and Chinese summary"
    );

    let en_card = PreviewCard::quota_with_forecast(
        &card,
        card.windows.first(),
        true,
        &tokens,
        None,
        Some(&forecast),
        &ui_hover,
        false,
    );
    assert!(en_card.contains_label("Forecast"), "missing en forecast label");
    assert!(
        en_card.contains_text("~By ") && en_card.contains_text(&tz_short_en),
        "en fuzzy forecast must show approximate deadline with timezone"
    );
    assert_eq!(en_card.detail(), "benefits");
    assert!(
        en_card.contains_text("Approx. by")
            && en_card.contains_text("hour TBD")
            && en_card.contains_text("Official reset scheduled tomorrow"),
        "hovering en fuzzy forecast row must inspect approximate detail and summary"
    );

    // Explicit clock time forecast renders concrete deadline with local/Beijing timezone.
    let mut exact_forecast = forecast.clone();
    if let Some(ev) = exact_forecast.active_forecast.as_mut() {
        ev.deadline = true;
        ev.expected_time_exact = true;
        ev.eta_text = Some("by 4pm PST".into());
        ev.original_text = "Reset lands by 4pm PST.".into();
    }
    let exact_zh = PreviewCard::quota_with_forecast(
        &card,
        card.windows.first(),
        true,
        &tokens,
        None,
        Some(&exact_forecast),
        &ui_hover,
        true,
    );
    assert!(exact_zh.contains_text(&tz_short_zh) && !exact_zh.contains_text("未定具体钟点"));
    assert!(exact_zh.contains_text(&format!("最晚 {tz_full_zh}")));
}

#[test]
fn subscription_period_text_uses_exact_calendar_days_without_plus_one_drift() {
    use chrono::TimeZone;
    use crate::dock::preview::format_subscription_period_text;
    let local_dt = |y, m, d, h, min, s| {
        Local
            .with_ymd_and_hms(y, m, d, h, min, s)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    };
    let manual_jan19 = local_dt(2027, 1, 19, 23, 59, 59);
    let now_dec30_eve = local_dt(2026, 12, 30, 22, 5, 0);
    let now_dec30_morn = local_dt(2026, 12, 30, 8, 0, 0);
    let now_jan19_morn = local_dt(2027, 1, 19, 9, 0, 0);
    let now_jan20 = local_dt(2027, 1, 20, 0, 1, 0);

    // Dec has 31 days -> 2026-12-30 to 2027-01-19 is always 20 calendar days, morning or evening.
    assert_eq!(
        format_subscription_period_text(manual_jan19, now_dec30_eve, None, true, false, true),
        "2027/01/19  ·  余 20 天"
    );
    assert_eq!(
        format_subscription_period_text(manual_jan19, now_dec30_morn, None, true, false, true),
        "2027/01/19  ·  余 20 天"
    );
    assert_eq!(
        format_subscription_period_text(manual_jan19, now_jan19_morn, None, true, false, true),
        "2027/01/19  ·  今日到期"
    );
    assert_eq!(
        format_subscription_period_text(manual_jan19, now_jan19_morn, None, true, true, true),
        "2027/01/19  ·  今日续费"
    );
    assert_eq!(
        format_subscription_period_text(manual_jan19, now_jan20, None, true, false, true),
        "2027/01/19  ·  已结束"
    );

    // Provider exact timestamp: morning vs afternoon never drifts by +1 day beyond 24h,
    // and switches to hours/minutes within 24h.
    let codex_jan12 = local_dt(2027, 1, 12, 13, 5, 5);
    assert_eq!(
        format_subscription_period_text(codex_jan12, now_dec30_eve, None, false, false, true),
        "2027/01/12  ·  余 13 天"
    );
    assert_eq!(
        format_subscription_period_text(
            codex_jan12,
            local_dt(2026, 12, 31, 9, 0, 0),
            None,
            false,
            false,
            true
        ),
        "2027/01/12  ·  余 12 天"
    );
    assert_eq!(
        format_subscription_period_text(
            codex_jan12,
            local_dt(2027, 1, 11, 14, 5, 5),
            None,
            false,
            false,
            true
        ),
        "2027/01/12  ·  23h 0m"
    );
}
