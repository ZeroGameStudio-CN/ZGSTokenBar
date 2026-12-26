//! Native Direct2D smoke render. The popup stays hidden and never captures the desktop.
use super::*;
use serde_json::json;
use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use zgs_core::ledger::{HeatmapDay, PeriodGrandTotal};
use zgs_core::providers::QuotaWindow;
use zgs_core::router::RouterDayBucket;
use zgs_core::sysmetrics::ProcessGroupMetric;

fn check_frame(renderer: &PreviewRenderer, name: &str) {
    assert_ne!(renderer.last_sig, 0, "{name}");
    let surface = &renderer.surface;
    let mut bmp = BITMAP::default();
    let size = std::mem::size_of::<BITMAP>() as i32;
    let mut data = unsafe {
        assert_eq!(GetObjectW(surface.bitmap.into(), size, Some((&raw mut bmp).cast())), size);
        assert!(!bmp.bmBits.is_null());
        std::slice::from_raw_parts(bmp.bmBits.cast::<u8>(), (surface.width * surface.height * 4) as usize)
            .to_vec()
    };
    assert!(data.chunks_exact(4).filter(|p| p[1] >= 140).count() > 250);
    let Some(dir) = std::env::var_os("ZGSTOKENBAR_PREVIEW_DIR") else {
        return;
    };
    for p in data.chunks_exact_mut(4) {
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
fn native_hover_frames() {
    let now = Utc::now();
    let mut ring = tests::sample_model(false).visible_rings.remove(0);
    ring.account_hint = Some("st***@example.com".into());
    ring.captured_at = Some(now - chrono::Duration::minutes(3));
    ring.remaining_percent = Some(72.0);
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
    })
    .collect();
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
        ..Default::default()
    };
    rate.sparkline_60s[59] = 186.4;
    for (id, name, speed, est, generating) in [
        ("codex", "Codex", 98.4, 43.2, 2),
        ("agy", "AGY", 51.7, 22.0, 1),
        ("claude", "Claude", 24.1, 0.0, 0),
        ("grok", "Grok", 12.2, 0.0, 0),
    ] {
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
    let router = RouterOverview {
        available: true,
        state: "running".into(),
        running_count: 2,
        queued_count: 2,
        verify_queued_count: 2,
        active_views: vec![
            json!({"projectName":"POB","state":"running","headline":"战斗场景与资源引用检查","startedAt":now.timestamp()-197}),
        ],
        verify_overview: Some(
            json!({"slots":[{"slotId":"v1","state":"busy","displayLabel":"Verify 01"},{"slotId":"v2","state":"idle","displayLabel":"Verify 02"}],
            "active":[{"slotId":"v1","displayName":"编辑器回归测试","startedAt":now.timestamp()-53,"phase":"running"}],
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
    let (w, h) = PreviewRenderer::unified_logical_size();
    let mut renderer = PreviewRenderer::new().unwrap();
    for (dpi, zh) in [(96, true), (144, false)] {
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
        let signature = |offset| {
            PreviewCard::rate(&rate, &tokens, &turns, &PreviewState { offset, ..Default::default() }, &sys, zh)
                .signature(640, 428, dpi, palette)
        };
        assert_ne!(signature(0), signature(1));
        assert_eq!(signature(1), signature(usize::MAX));
        for (name, frame) in [
            ("rate", PreviewCard::rate(&rate, &tokens, &turns, &ui, &sys, zh)),
            ("system", PreviewCard::system(&sys, &ui, zh)),
            ("quota", PreviewCard::quota(&ring, &ui, zh)),
            ("router", PreviewCard::router(&router, "today", &ui, zh)),
        ] {
            let start = std::time::Instant::now();
            renderer.present(hwnd, dpi, palette, &frame);
            eprintln!("{name} at {dpi} dpi {:?}", start.elapsed());
            check_frame(&renderer, &format!("{name}-{dpi}"));
        }
        let hovering = |x, y| PreviewState { pointer: Some((x, y)), pinned: true, ..Default::default() };
        for (kind, frame) in [
            ("history", PreviewCard::rate(&rate, &tokens, &turns, &hovering(156, 191), &sys, zh)),
            ("session", PreviewCard::rate(&rate, &tokens, &turns, &hovering(415, 164), &sys, zh)),
            ("provider", PreviewCard::rate(&rate, &tokens, &turns, &hovering(124, 302), &sys, zh)),
            ("day", PreviewCard::rate(&rate, &tokens, &turns, &hovering(389, 343), &sys, zh)),
            ("metric", PreviewCard::system(&sys, &hovering(140, 139), zh)),
            ("process", PreviewCard::system(&sys, &hovering(422, 156), zh)),
            ("quota", PreviewCard::quota(&ring, &hovering(389, 222), zh)),
            ("task", PreviewCard::router(&router, "today", &hovering(377, 108), zh)),
            ("duration", PreviewCard::router(&router, "today", &hovering(55, 213), zh)),
        ] {
            assert_eq!(frame.detail(), kind);
            renderer.present(hwnd, dpi, palette, &frame);
            check_frame(&renderer, &format!("focus-{kind}-{dpi}"));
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
    assert!(ui.scroll(2, 8));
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
