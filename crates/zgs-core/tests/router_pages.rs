//! Isolated, read-only Router fixtures. No production addresses or queue commands.
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zgs_core::router::RouterClient;

async fn fixture() -> (RouterClient, Arc<AtomicBool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let offline = Arc::new(AtomicBool::new(false));
    let failed = offline.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET "));
            let target = req.split_whitespace().nth(1).unwrap();
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let arg = |k: &str| {
                query.split('&').filter_map(|x| x.split_once('=')).find(|x| x.0 == k).map(|x| x.1).unwrap_or("")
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
                        .collect::<Vec<Value>>();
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
    (RouterClient::new(&base), offline)
}

#[tokio::test]
async fn all_sources_merge_before_paging_and_never_report_failed_verify_as_idle() {
    let (c, fail) = fixture().await;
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
