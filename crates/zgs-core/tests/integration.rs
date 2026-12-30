use std::fs;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::json;
use zgs_core::dpapi::{decrypt_cockpit_envelope, dpapi_protect, dpapi_unprotect};
use zgs_core::ipc::{ApiRequestEnvelope, ApiResponseEnvelope, invoke_pipe, spawn_pipe_server};
use zgs_core::ledger::UnifiedTokenLedger;
use zgs_core::paths::{AppPaths, codex_account_selector};
use zgs_core::providers::accounts::manage_codex_accounts;
use zgs_core::rate::{ResponseSample, compute_live_rate};
use zgs_core::scanner::UnifiedConversationScanner;
use zgs_core::settings::{AppSettings, PROVIDER_AGY, PROVIDER_CODEX, SettingsError};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("zgs-rust-test-{tag}-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn settings_preserve_unknown_fields_and_protect_future_schema() {
    let dir = temp_dir("settings");
    let paths = AppPaths::for_data_dir(dir.clone());
    fs::write(
        paths.settings_path(),
        r#"{"schemaVersion":2,"locale":"en-US","customLegacyField":{"keep":42}}"#,
    )
    .unwrap();
    let mut s = AppSettings::load_checked(&paths).unwrap();
    assert_eq!(s.locale, "en-US");
    assert!(s.extra.contains_key("customLegacyField"));
    s.refresh_minutes = 12;
    s.save(&paths).unwrap();

    let reloaded = AppSettings::load_checked(&paths).unwrap();
    assert_eq!(reloaded.refresh_minutes, 12);
    assert_eq!(reloaded.extra["customLegacyField"]["keep"], 42);

    // Future schema must be refused without overwriting!
    let future = r#"{"schemaVersion":999,"locale":"zh-CN"}"#;
    fs::write(paths.settings_path(), future).unwrap();
    let err = AppSettings::load_checked(&paths).unwrap_err();
    assert!(matches!(err, SettingsError::FutureSchema(999)));
    assert!(s.save(&paths).is_err());
    assert_eq!(fs::read_to_string(paths.settings_path()).unwrap(), future);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn codex_historical_baseline_ledger_preserves_exact_total() {
    let dir = temp_dir("ledger");
    let paths = AppPaths::for_data_dir(dir.clone());
    let index = json!({
        "schemaVersion": 9,
        "historicalBaselineTokens": 1_000_000_000_000i64,
        "historicalBaselineAt": "2026-10-01T00:00:00Z",
        "files": [
            {
                "key": "abc",
                "length": 100,
                "lastWriteTimeUtcTicks": 639273297436002704i64,
                "hasTokenData": true,
                "totalTokens": 5000,
                "lastTotalTokens": 5000,
                "baselineTokens": 3000,
                "accountingVersion": 2
            }
        ],
        "conversationHistory": []
    });
    fs::write(paths.codex_ledger_path(), serde_json::to_vec(&index).unwrap()).unwrap();
    let ledger = UnifiedTokenLedger::new(paths);
    // Exact formula: 1_000_000_000_000 + (5000 - 3000) = 1_000_000_002_000
    assert_eq!(ledger.summary().codex_total, 1_000_000_002_000);
    assert_eq!(ledger.summary().all_time_total, 1_000_000_002_000);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn codex_ledger_uses_case_sensitive_key_and_deduplicates_lowercase_entries() {
    let dir = temp_dir("ledger-case");
    let mut paths = AppPaths::for_data_dir(dir.join("data"));
    paths.codex_home = dir.join("codex");
    paths.cockpit_dir = dir.join("cockpit-empty");
    paths.agy_dir = dir.join("agy-empty");
    paths.claude_dir = dir.join("claude-empty");
    paths.grok_dir = dir.join("grok-empty");
    paths.bridge_registry = dir.join("missing.json");

    let now = Utc::now();
    let sess_dir = paths
        .codex_home
        .join("sessions")
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string())
        .join(now.format("%d").to_string());
    fs::create_dir_all(&sess_dir).unwrap();
    let filename = "rollout-2026-12-25T06-00-00-01a2abe8-0000-0000-0000-000000000001.jsonl";
    let file_path = sess_dir.join(filename);
    let ts = now.format("%Y-%m-%dT%H:%M:%SZ");
    let line = format!(
        "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"total_tokens\":50000,\"input_tokens\":45000,\"cached_input_tokens\":30000,\"output_tokens\":5000}},\"last_token_usage\":{{\"total_tokens\":50000,\"input_tokens\":45000,\"cached_input_tokens\":30000,\"output_tokens\":5000}}}}}}}}\n"
    );
    fs::write(&file_path, &line).unwrap();
    let file_len = fs::metadata(&file_path).unwrap().len() as i64;

    let orig_key = zgs_core::paths::sha256_hex(filename.as_bytes());
    let low_key = zgs_core::paths::sha256_hex(filename.to_ascii_lowercase().as_bytes());
    assert_ne!(orig_key, low_key);

    let index_json = json!({
        "schemaVersion": 9,
        "historicalBaselineTokens": 100000,
        "historicalBaselineAt": "2026-01-01T00:00:00Z",
        "files": [
            {
                "key": orig_key,
                "length": file_len,
                "lastWriteTimeUtcTicks": 1,
                "hasTokenData": true,
                "totalTokens": 50000,
                "lastTotalTokens": 50000,
                "accountingVersion": 2,
                "baselineTokens": 0,
                "spendAccountingVersion": 1
            },
            {
                "key": low_key,
                "length": file_len,
                "lastWriteTimeUtcTicks": 1,
                "hasTokenData": true,
                "totalTokens": 50000,
                "lastTotalTokens": 50000,
                "accountingVersion": 2,
                "baselineTokens": 0
            }
        ]
    });
    fs::create_dir_all(&paths.data_dir).unwrap();
    fs::write(paths.codex_ledger_path(), serde_json::to_vec(&index_json).unwrap()).unwrap();

    let mut ledger = UnifiedTokenLedger::new(paths.clone());
    let summary = ledger.refresh(now);
    assert_eq!(summary.codex_total, 150_000);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dpapi_and_cockpit_aes_gcm_round_trip() {
    let secret = b"synthetic-test-secret-payload";
    let enc = dpapi_protect(secret).unwrap();
    assert_ne!(enc, secret);
    let dec = dpapi_unprotect(&enc).unwrap();
    assert_eq!(dec, secret);

    let key_bytes = [7u8; 32];
    let nonce_bytes = [3u8; 12];
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), br#"{"account_id":"u1","email":"a@b.test"}"#.as_ref())
        .unwrap();
    let env = json!({
        "version": 1,
        "algorithm": "AES-256-GCM",
        "nonce": base64::engine::general_purpose::STANDARD.encode(nonce_bytes),
        "ciphertext": base64::engine::general_purpose::STANDARD.encode(ct),
    });
    let out = decrypt_cockpit_envelope(&key_bytes, &env).unwrap();
    assert_eq!(out["account_id"], "u1");
}

#[test]
fn agy_single_step_turn_computes_nonzero_elapsed_and_speed() {
    let dir = temp_dir("agy");
    let mut paths = AppPaths::for_data_dir(dir.join("data"));
    paths.agy_dir = dir.join("agy");
    paths.codex_home = dir.join("codex-empty");
    paths.cockpit_dir = dir.join("cockpit-empty");
    paths.claude_dir = dir.join("claude-empty");
    paths.grok_dir = dir.join("grok-empty");
    paths.bridge_registry = dir.join("missing.json");

    let log_dir = paths.agy_dir.join("brain").join("conv-1").join(".system_generated").join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let now = Utc::now();
    let start = (now - ChronoDuration::seconds(10)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let content = format!(
        "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{start}\",\"content\":\"hello\"}}\n\
         {{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{start}\",\"model\":\"gemini-4-neon\",\"input_tokens\":1000,\"cache_read_tokens\":800,\"output_tokens\":1000,\"tool_calls\":[]}}\n"
    );
    fs::write(log_dir.join("transcript.jsonl"), content).unwrap();

    let mut scanner = UnifiedConversationScanner::new();
    let snap = scanner.refresh(&paths, now);
    assert_eq!(snap.turns.len(), 1);
    let turn = &snap.turns[0];
    assert!(turn.completed);
    assert!(turn.elapsed_seconds >= 5.0, "expected ~10s elapsed, got {}", turn.elapsed_seconds);
    assert!(turn.last_response_tok_s.is_some());
    assert!(turn.turn_avg_tok_s.is_some());
    assert!(snap.live_rate.total_tok_s.unwrap_or(0.0) > 20.0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_provider_window_shares_sum_to_total_and_100_percent() {
    let now = Utc::now();
    let samples = vec![
        ResponseSample {
            provider_id: PROVIDER_CODEX.into(),
            session_id: "c1".into(),
            turn_id: Some("t1".into()),
            model: Some("gpt-6.3".into()),
            start: now - ChronoDuration::seconds(20),
            end: now - ChronoDuration::seconds(10),
            output_tokens: 900,
            sample_key: None,
            is_pure_llm_duration: true,
        },
        ResponseSample {
            provider_id: PROVIDER_AGY.into(),
            session_id: "a1".into(),
            turn_id: Some("t1".into()),
            model: Some("gemini-4".into()),
            start: now - ChronoDuration::seconds(15),
            end: now - ChronoDuration::seconds(5),
            output_tokens: 300,
            sample_key: None,
            is_pure_llm_duration: true,
        },
    ];
    let rate = compute_live_rate(&samples, &[], now);
    let total = rate.total_tok_s.unwrap();
    // (900 + 300) / 30s = 40.0 tok/s
    assert!((total - 40.0).abs() < 0.05);
    assert_eq!(rate.providers.len(), 2);
    assert!((rate.providers[0].share_percent - 75.0).abs() < 0.1);
    assert!((rate.providers[1].share_percent - 25.0).abs() < 0.1);
    assert_eq!(rate.sparkline_60s.len(), 60);
}

#[test]
fn codex_accounts_dpapi_import_and_remove_workflow() {
    let dir = temp_dir("codex-acc");
    let paths = AppPaths::for_data_dir(dir.join("data"));
    let backup = dir.join("acc.json");
    fs::write(
        &backup,
        r#"[{"account_id":"acct-1","email":"dev@example.test","access_token":"tok1","refresh_token":"ref1","plan_type":"pro"}]"#,
    )
    .unwrap();
    let f = vec![backup.to_string_lossy().to_string()];
    let sel = codex_account_selector("acct-1");

    let prev = manage_codex_accounts(&paths, "preview", &f, &[], false, 0, false).unwrap();
    assert_eq!(prev.total, 1);
    assert_eq!(prev.accounts[0].id, sel);
    assert!(!paths.codex_imports_path().exists());

    let imp = manage_codex_accounts(&paths, "import", &f, std::slice::from_ref(&sel), false, 0, false).unwrap();
    assert_eq!(imp.changed, 1);
    assert!(paths.codex_imports_path().exists());

    let rem = manage_codex_accounts(&paths, "remove", &[], std::slice::from_ref(&sel), false, 0, false).unwrap();
    assert_eq!(rem.changed, 1);
    assert!(!paths.codex_imports_path().exists());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn named_pipe_rpc_round_trip() {
    let pipe = format!(r"\\.\pipe\ZGSTokenBar.test.{}", uuid::Uuid::new_v4().simple());
    spawn_pipe_server(pipe.clone(), |req| async move {
        ApiResponseEnvelope::ok(req.request_id, json!({"echo": req.method}))
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let resp = invoke_pipe(
        &pipe,
        &ApiRequestEnvelope {
            schema_version: 1,
            request_id: "r1".into(),
            method: "host.describe".into(),
            params: None,
        },
        Duration::from_secs(3),
    )
    .await;
    assert!(resp.ok);
    assert_eq!(resp.result.unwrap()["echo"], "host.describe");
}

struct UsageRoot(AppPaths);
impl UsageRoot {
    fn new() -> Self {
        let d = temp_dir("usage");
        let mut paths = AppPaths::for_data_dir(d.clone());
        paths.codex_home = d.join("codex");
        paths.cockpit_dir = d.join("cockpit");
        paths.agy_dir = d.join("agy");
        paths.claude_dir = d.join("claude");
        paths.grok_dir = d.join("grok");
        paths.bridge_registry = d.join("missing.json");
        Self(paths)
    }
    fn write(&self, rel: &str, body: &str) {
        let p = self.0.data_dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
}
impl Drop for UsageRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.data_dir);
    }
}

#[test]
fn ledger_incremental_matches_cold_across_reset_model_and_day() {
    use chrono::Local;
    let now = Utc::now();
    let old = now - ChronoDuration::days(1);
    let count = |n: i64, ts| {
        format!(
            "{}\n",
            json!({"timestamp":ts,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":n,"input_tokens":n*4/5,"output_tokens":n/5}}}})
        )
    };
    let model = |m: &str| format!("{}\n", json!({"type":"turn_context","payload":{"model":m}}));
    let f = "codex/sessions/rollout-demo.jsonl";
    let a = UsageRoot::new();
    let b = UsageRoot::new();
    let mut ledger = UnifiedTokenLedger::new(a.0.clone());
    let mut data = model("gpt-5") + &count(100, old);
    a.write(f, &data);
    assert_eq!(ledger.refresh(now).all_time_total, 100);
    data += &count(200, old);
    data += &model("gpt-5-mini");
    data += &count(50, now);
    a.write(f, &data);
    b.write(f, &data);
    let inc = ledger.refresh(now);
    let cold = UnifiedTokenLedger::new(b.0.clone()).refresh(now);
    assert_eq!(inc.all_time_total, 250);
    assert_eq!(
        inc.today_total,
        if old.with_timezone(&Local).date_naive() == Local::now().date_naive() { 250 } else { 50 }
    );
    assert_eq!(inc.today_total, cold.today_total);
    assert_eq!(inc.today_usd_estimate, cold.today_usd_estimate);
    assert_eq!(inc.all_time_total, cold.all_time_total);
    a.write(f, &count(50, now));
    assert_eq!(ledger.refresh(now).all_time_total, 250);
}

#[test]
fn deduplicates_corrections_and_switches_sources_without_adding_ledgers() {
    let now = Utc::now();
    let root = UsageRoot::new();
    let mut ledger = UnifiedTokenLedger::new(root.0.clone());
    let agy = "agy/brain/t/.system_generated/logs/transcript.jsonl";
    let claude = "claude/projects/p/chat.jsonl";
    let step = |n| {
        format!(
            "{}\n",
            json!({"created_at":now,"type":"PLANNER_RESPONSE","input_tokens":1000,"output_tokens":n,"step_index":1})
        )
    };
    let part = |id: Option<&str>, n, m| {
        format!(
            "{}\n",
            json!({"timestamp":now,"type":"assistant","requestId":"r","message":{"id":id,"usage":{"input_tokens":n,"output_tokens":m}}})
        )
    };
    root.write(agy, &step(120));
    root.write(claude, &part(None, 1000, 120));
    assert_eq!(ledger.refresh(now).all_time_total, 2240);
    root.write(agy, &(step(120) + &step(300) + &step(300)));
    root.write(claude, &(part(None, 1000, 120) + &part(Some("id"), 0, 300) + &part(None, 0, 300)));
    assert_eq!(ledger.refresh(now).all_time_total, 2600);
    let usage = json!({"inputTokens":1000,"outputTokens":300,"totalTokens":1300});
    root.write(
        "grok/sessions/x/updates.jsonl",
        &format!("{}\n", json!({"timestamp":now,"params":{"update":{"responseId":"r","usage":usage}}})),
    );
    root.write("grok/sessions/x/usage.json", "{");
    assert_eq!(ledger.refresh(now).all_time_total, 3900);
    root.write("grok/sessions/x/usage.json", &json!({"turns":[usage]}).to_string());
    let record = format!(
        "{}\n",
        json!({"timestamp":now,"type":"token_usage_record","payload":{"response_id":"r","usage":{"input_tokens":1000,"output_tokens":300}}})
    );
    let file = "codex/sessions/rollout-fallback.jsonl";
    root.write(file, &record);
    assert_eq!(ledger.refresh(now).all_time_total, 5200);
    root.write(file,&(record+&format!("{}\n",json!({"type":"event_msg","timestamp":now,"payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":1300,"input_tokens":1000}}}}))));
    assert_eq!(ledger.refresh(now).all_time_total, 5200);
}

#[test]
fn settings_merge_concurrent_edits_and_refuse_corrupt_input() {
    let r = UsageRoot::new();
    let mut a = AppSettings::load_checked(&r.0).unwrap();
    let mut b = a.clone();
    a.refresh_minutes = 19;
    b.locale = "en-US".into();
    a.save(&r.0).unwrap();
    b.save(&r.0).unwrap();
    let merged = AppSettings::load_checked(&r.0).unwrap();
    assert_eq!(merged.refresh_minutes, 19);
    assert_eq!(merged.locale, "en-US");
    r.write("settings.json", "{");
    assert!(merged.save(&r.0).is_err());
    assert_eq!(fs::read_to_string(r.0.settings_path()).unwrap(), "{");
}

#[test]
fn streamed_summary_matches_saved_index_and_preserves_legacy_history() {
    let root = UsageRoot::new();
    let now = Utc::now();
    let day = chrono::Local::now().date_naive().to_string();
    let mut index = json!({
        "schemaVersion": 9,
        "historicalBaselineTokens": 1000000,
        "historicalBaselineAt": now-ChronoDuration::days(2),
        "conversationHistory": [
            {"future": {"samples":[{"id":"a","text":"中文 \"abc\"\n"}, null, {"model":"test"}]}},
            null, 123, "opaque"
        ],
        "files":[
            {"key":"legacy","hasTokenData":true,"accountingVersion":1,"legacyLifetimeOnly":true,
                "totalTokens":2000,"baselineTokens":2000},
            {"key":"first","hasTokenData":true,"accountingVersion":2,"totalTokens":1500,"baselineTokens":1000,
                "latestLocalDate":day,"latestDayTokens":500},
            {"key":"priced","hasTokenData":true,"accountingVersion":2,"totalTokens":1000,"baselineTokens":0,
                "inputTokens":800,"cachedInputTokens":250,"dailyModelUsage":[
                    {"localDate":day,"model":"gpt-5","inputTokens":800,"cachedInputTokens":250,"outputTokens":200}
                ]}
        ]
    });
    let baseline = root.0.codex_ledger_path();
    fs::write(&baseline, index.to_string()).unwrap();
    let mut ledger = UnifiedTokenLedger::new(root.0.clone());
    assert_eq!(ledger.summary().all_time_total, 1001500);
    let record = json!({"type":"token_usage_record","timestamp":now,
        "payload":{"model":"gpt-5","usage":{"input_tokens":900,"output_tokens":100}}});
    root.write("codex/sessions/rollout-append.jsonl", &format!("{record}\n"));
    let step = json!({"type":"PLANNER_RESPONSE","created_at":now,
        "model":"gemini","step_index":1,"input_tokens":700,"output_tokens":300});
    root.write("agy/brain/t/.system_generated/logs/transcript.jsonl", &format!("{step}\n"));
    let hot = ledger.refresh(now);
    assert_eq!(hot.all_time_total, 1003500);
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&baseline).unwrap()).unwrap();
    assert_eq!(saved["conversationHistory"], index["conversationHistory"]);
    assert_eq!(saved["historicalBaselineTokens"], index["historicalBaselineTokens"]);
    let mut after = serde_json::to_value(ledger.load_snapshot()).unwrap();
    let mut before = serde_json::to_value(hot).unwrap();
    for s in [&mut before, &mut after] { s.as_object_mut().unwrap().remove("updatedAt"); }
    assert_eq!(before, after);
    index["conversationHistory"] = serde_json::Value::Null;
    index["files"] = serde_json::Value::Null;
    fs::write(&baseline, index.to_string()).unwrap();
    let mut empty = UnifiedTokenLedger::new(root.0.clone());
    assert_eq!(empty.summary().codex_total, 1000000);
    assert_eq!(empty.refresh(now).codex_total, 1001000);
}

#[tokio::test]
async fn all_sources_merge_before_paging_and_never_report_failed_verify_as_idle() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zgs_core::router::RouterClient;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fail = Arc::new(AtomicBool::new(false));
    let failed = fail.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET "));
            let target = req.split_whitespace().nth(1).unwrap();
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let arg = |k: &str| {
                query
                    .split('&')
                    .filter_map(|x| x.split_once('='))
                    .find(|x| x.0 == k)
                    .map(|x| x.1)
                    .unwrap_or("")
            };
            let mut status = "200 OK";
            let val = match path {
                "/health" => json!({"instanceId":"test","capabilities":["verify-overview"]}),
                "/api/projects" => json!([{"key":"p","name":"P","recorded":60,"pending":65}]),
                "/api/view" => json!({"queuedCount":65}),
                "/api/verify/overview" if failed.load(Ordering::SeqCst) => {
                    status = "503 Unavailable";
                    json!({})
                }
                "/api/verify/overview" => json!({
                    "slots":[{"slotId":"v1","state":"leased","leaseSubmissionId":"new","leasedAt":180},
                             {"slotId":"v2","state":"clean","updatedAt":10}],
                    "active":[{"id":"old","slotId":"v1","phase":"blocked_needs_operator","startedAt":1},
                              {"id":"new","slotId":"v1","phase":"verifying","startedAt":190,"createdAt":100},
                              {"id":"old2","slotId":"v2","phase":"blocked_needs_operator","startedAt":2}],
                    "counts":{"queued":6}
                }),
                "/api/queue" | "/api/history" | "/api/verify/history" => {
                    let project = arg("project");
                    let prefix = if project.is_empty() { "verify" } else { project };
                    let total: usize = if path == "/api/queue" {
                        65
                    } else if matches!(prefix, "verify" | "p") {
                        60
                    } else {
                        1
                    };
                    let start: usize = arg("offset").parse().unwrap();
                    let size = arg("limit").parse::<usize>().unwrap().min(25);
                    let rows = (start..total.min(start + size))
                        .map(|i| json!({"id":format!("{prefix}-{i}"),"createdAt":100-i}))
                        .collect::<Vec<serde_json::Value>>();
                    json!({"items":rows,"total":total,"queueVersion":"v1","days":[{"date":"2026-12-26","total":total}]})
                }
                _ => panic!("unexpected fixture request {target}"),
            };
            let body = val.to_string();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });

    let c = RouterClient::new(&base);
    let ov = c.poll_overview().await;
    assert_eq!(ov.direct_queued.len(), 65);
    assert_eq!((ov.running_count, ov.verify_queued_count), (1, 6));
    let view = ov.verify_overview.as_ref().unwrap();
    assert_eq!(view["slots"][0]["currentLease"]["occupiedSince"], 180.);
    assert_eq!(view["slots"][0]["currentLease"]["queueSeconds"], 80.);
    assert!(view["slots"][1]["currentLease"].is_null());
    assert!(ov.available && !ov.stale);
    for (scope, verify, total) in [("all", false, 60), ("all", true, 120), ("p", true, 120)] {
        let mut ids = std::collections::HashSet::new();
        for off in [0, 50, 100] {
            let (items, reported, _, meta) = c
                .fetch_scoped_history_filtered(&ov.projects, verify, scope, None, "all", "all", "all", "", off, 50)
                .await;
            assert!(!meta.incomplete);
            assert_eq!(reported, total);
            for row in items {
                assert!(ids.insert(row["id"].as_str().unwrap().to_owned()));
            }
        }
        assert_eq!(ids.len(), total);
    }
    let projects = (0..19).map(|n| json!({"key":format!("project-{n}"),"recorded":1})).collect::<Vec<_>>();
    let days = c.fetch_all_history_days(&projects, false).await;
    assert_eq!(days[0].total, 19);
    let (items, total, days, _) =
        c.fetch_scoped_history_filtered(&projects, false, "all", None, "all", "all", "all", "", 0, 50).await;
    assert_eq!((items.len(), total, days[0].total), (19, 19, 19));
    fail.store(true, Ordering::SeqCst);
    let down = c.poll_overview().await;
    assert!(down.stale && down.attention && down.error.is_some());
    assert_ne!(down.state, "idle");
}

#[tokio::test]
async fn dual_source_v6_primary_merges_direct_projects_days_and_falls_back_cleanly() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zgs_core::router::RouterClient;

    let dc_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dc_base = format!("http://{}", dc_listener.local_addr().unwrap());
    let dc_down = Arc::new(AtomicBool::new(false));
    let dc_down_flag = dc_down.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = dc_listener.accept().await {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req.split_whitespace().nth(1).unwrap_or("/");
            let (path, _) = target.split_once('?').unwrap_or((target, ""));
            let (status, val) = if dc_down_flag.load(Ordering::SeqCst) {
                ("503 Service Unavailable", json!({"error": "dc down"}))
            } else {
                match path {
                    "/health" => ("200 OK", json!({"instanceId": "dc-18761", "capabilities": ["verify-overview", "verify-history"]})),
                    "/api/projects" => ("200 OK", json!([
                        {"key": "k_zgs5", "name": "ZGSProject_5", "recorded": 5, "pending": 0, "running": false},
                        {"key": "k_ze", "name": "ZE_DevHost", "recorded": 0, "pending": 0, "running": false}
                    ])),
                    "/api/verify/overview" => ("200 OK", json!({
                        "slots": [
                            {"slotId": "POB_Headless", "hostId": "local", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21180}
                        ],
                        "active": [],
                        "queued": [],
                        "counts": {"queued": 0}
                    })),
                    "/api/verify/history" => ("200 OK", json!({
                        "items": [{
                            "id": "verify:fb-1",
                            "slotId": "POB_M5_Verify_03",
                            "slotLabel": "POB 无头",
                            "displayName": "verify:pob-from-18761",
                            "verifyOnly": true,
                            "createdLocal": "2026-12-30T02:15:00+08:00",
                            "outcome": "completed",
                            "occupiedSeconds": 60.0
                        }],
                        "total": 1,
                        "days": [{
                            "date": "2026-12-30",
                            "total": 10,
                            "counts": {"completed": 8, "failed": 2, "cancelled": 0},
                            "durations": {
                                "dispatchedCount": 10,
                                "measuredCount": 10,
                                "occupiedSeconds": 1200.0,
                                "executionSeconds": 1200.0,
                                "cleanupSeconds": 100.0,
                                "editorActiveSeconds": 700.0,
                                "routerOverheadSeconds": 500.0,
                                "nonEditorScriptSeconds": 0.0,
                                "unmeasuredSeconds": 0.0,
                                "zeroEditorScriptCount": 0
                            }
                        }]
                    })),
                    "/api/history" => ("200 OK", json!({
                        "items": [],
                        "total": 1,
                        "days": [{
                            "date": "2026-12-30",
                            "total": 2,
                            "counts": {"completed": 2, "failed": 0, "cancelled": 0},
                            "durations": {
                                "dispatchedCount": 2,
                                "measuredCount": 2,
                                "occupiedSeconds": 300.0,
                                "executionSeconds": 300.0,
                                "cleanupSeconds": 0.0,
                                "editorActiveSeconds": 200.0,
                                "routerOverheadSeconds": 100.0,
                                "nonEditorScriptSeconds": 0.0,
                                "unmeasuredSeconds": 0.0,
                                "zeroEditorScriptCount": 0
                            }
                        }]
                    })),
                    _ => ("404 Not Found", json!({"error": "not found"})),
                }
            };
            let body = val.to_string();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });

    let v6_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let v6_base = format!("http://{}", v6_listener.local_addr().unwrap());
    let v6_down = Arc::new(AtomicBool::new(false));
    let v6_down_flag = v6_down.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = v6_listener.accept().await {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req.split_whitespace().nth(1).unwrap_or("/");
            let (path, _) = target.split_once('?').unwrap_or((target, ""));
            let (status, val) = if v6_down_flag.load(Ordering::SeqCst) {
                ("503 Service Unavailable", json!({"error": "v6 down"}))
            } else {
                match path {
                    "/api/health" => ("200 OK", json!({
                        "ok": true,
                        "engine": "v6-rust",
                        "draining": false,
                        "rolloutPaused": false,
                        "inFlight": 1,
                        "portableStateKey": "abcdef0123456789",
                        "admission": {
                            "availableMb": 12000.0,
                            "commitHeadroomMb": 19000.0,
                            "cpuPercent": 70.0,
                            "limit": 3,
                            "pressure": "normal",
                            "startBudgetMb": 5500
                        },
                        "compute": {
                            "fresh": true,
                            "mode": "managed",
                            "warmOnly": false,
                            "revision": "f962c1661470edae81c88aae37029ec75611535d",
                            "target": {"release_seq": 1441},
                            "limits": {"local": 0, "zgs-dev-macos-01": 3}
                        }
                    })),
                    "/api/verify/overview" => ("200 OK", json!({
                        "slots": [
                            {"slotId": "POB_Headless", "hostId": "local", "state": "clean", "capabilities": ["checkin", "headless"], "loadedChangeset": 21188},
                            {"slotId": "POB_M5_Verify_03", "hostId": "zgs-dev-macos-01", "state": "leased", "leaseSubmissionId": "m5-live", "leasedAt": 1700000100, "capabilities": ["checkin", "headless"], "loadedChangeset": 21189}
                        ],
                        "active": [
                            {"id": "old-blk", "slotId": "POB_Headless", "phase": "blocked_needs_operator", "outcome": "unknown"},
                            {"id": "m5-live", "slotId": "POB_M5_Verify_03", "displayName": "land:m5-equal-checkin", "phase": "verifying", "createdAt": 1700000080, "startedAt": 1700000100}
                        ],
                        "queued": [],
                        "counts": {"queued": 0, "blocked": 1, "running": 1}
                    })),
                    "/api/verify/history" => ("200 OK", json!({
                        "available": true,
                        "items": [
                            {
                                "id": "verify:v6-1",
                                "slotId": "POB_M5_Verify_03",
                                "slotLabel": "POB_M5_Verify_03",
                                "repoBranchKey": "POB:/main",
                                "displayName": "land:m5-equal-checkin",
                                "verifyOnly": false,
                                "landedChangeset": 21189,
                                "createdLocal": "2026-12-30T02:15:43+08:00",
                                "outcome": "completed",
                                "occupiedSeconds": 55.0,
                                "executionSeconds": 55.0
                            },
                            {
                                "id": "verify:v6-p5-1",
                                "slotId": "P5_Headless_01",
                                "slotLabel": "P5_Headless_01",
                                "repoBranchKey": "ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912",
                                "displayName": "verify:p5-polish",
                                "verifyOnly": true,
                                "createdLocal": "2026-12-30T03:00:00+08:00",
                                "outcome": "completed",
                                "occupiedSeconds": 40.0,
                                "executionSeconds": 40.0
                            }
                        ],
                        "total": 2,
                        "limit": 100,
                        "offset": 0
                    })),
                    _ => ("404 Not Found", json!({"error": "not found"})),
                }
            };
            let body = val.to_string();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });

    let c = RouterClient::with_urls(&dc_base, &v6_base);

    // 1) Both up: v6 primary verify + compute admission + Direct Core unmanaged projects intact + merged days!
    let ov = c.poll_overview().await;
    assert!(ov.available && !ov.stale);
    assert_eq!(ov.instance_id, "dc-18761");
    assert_eq!(ov.verify_source.as_deref(), Some("v6-direct"));
    assert_eq!(ov.running_count, 1);
    assert_eq!(ov.verify_blocked_count, 1);
    assert_eq!(ov.projects.len(), 2);
    assert!(ov.projects.iter().any(|p| p["name"] == "ZGSProject_5"));
    assert!(ov.projects.iter().any(|p| p["name"] == "ZE_DevHost"));
    let ca = ov.compute_admission.as_ref().unwrap();
    assert_eq!(ca.target_seq, Some(1441));
    assert_eq!(ca.summary_zh, "9950 0/1 内存受限 · M5 3/3 可派单");

    // 18762 history omits `days` -> merged cleanly from 18761 verify + Direct Core project days!
    let days = c.fetch_all_history_days(&ov.projects, true).await;
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].total, 12); // 10 verify + 2 direct
    assert!((days[0].occupied_seconds - 1500.0).abs() < 0.01);
    assert!((days[0].editor_active_seconds - 900.0).abs() < 0.01);

    // 2) v6 down -> transparent fallback to Direct Core 18761!
    v6_down.store(true, Ordering::SeqCst);
    let fb = c.poll_overview().await;
    assert!(fb.available && !fb.stale);
    assert_eq!(fb.verify_source.as_deref(), Some("direct-core-fallback"));
    assert_eq!(fb.verify_overview.as_ref().unwrap()["slots"][0]["slotId"], "POB_Headless");
    let hist_fb = c.read_verify_history("all", "all", "", 0, 5).await.unwrap();
    assert_eq!(hist_fb["items"][0]["slotLabel"], "POB_M5_Verify_03");
    assert_eq!(hist_fb["items"][0]["hostLabel"], "M5");

    // 3) Direct Core down, v6 up -> stays available, derives non-zero days, and filters v6-only projects cleanly!
    v6_down.store(false, Ordering::SeqCst);
    dc_down.store(true, Ordering::SeqCst);
    let v6_only = c.poll_overview().await;
    assert!(v6_only.available && !v6_only.stale);
    assert_eq!(v6_only.verify_source.as_deref(), Some("v6-direct"));
    assert!(v6_only.projects.is_empty());
    let derived_days = c.fetch_all_history_days(&[], true).await;
    assert_eq!(derived_days.len(), 1);
    assert_eq!(derived_days[0].date, "2026-12-30");
    assert!((derived_days[0].occupied_seconds - 95.0).abs() < 0.01);

    let (p5_items, p5_total, p5_days, p5_meta) = c
        .fetch_scoped_history_filtered(&[], true, "ZGSProject_5", None, "all", "all", "all", "", 0, 50)
        .await;
    assert!(!p5_meta.incomplete);
    assert_eq!(p5_total, 1);
    assert_eq!(p5_items.len(), 1);
    assert_eq!(p5_items[0]["id"], "verify:v6-p5-1");
    assert_eq!(p5_items[0]["hostLabel"], "9950");
    assert_eq!(p5_days.len(), 1);
    assert!((p5_days[0].occupied_seconds - 40.0).abs() < 0.01);
}
