use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ROUTER_BASE_URL: &str = "http://127.0.0.1:18761";

/// Direct Core + Verify Router v5 client (legacy pre-direct journal code dropped).
#[derive(Clone)]
pub struct RouterClient {
    http: Client,
    base_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouterOverview {
    pub available: bool,
    pub instance_id: String,
    pub observed_at: Option<DateTime<Utc>>,
    pub state: String, // "running" | "queued" | "idle" | "unavailable"
    pub queued_count: i64,
    pub verify_queued_count: i64,
    pub running_count: i64,
    pub projects: Vec<Value>,
    pub active_views: Vec<Value>,
    pub verify_overview: Option<Value>,
    pub error: Option<String>,
}

impl Default for RouterClient {
    fn default() -> Self {
        Self::new(ROUTER_BASE_URL)
    }
}

impl RouterClient {
    pub fn new(base_url: &str) -> Self {
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    pub async fn get_json(&self, route: &str) -> Result<Value, String> {
        let url = format!("{}/{}", self.base_url, route.trim_start_matches('/'));
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Router unavailable: {e}"))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Router read failed: {e}"))?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("Router response too large".into());
        }
        if !status.is_success() {
            let msg = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("error").or_else(|| v.get("detail")).and_then(|x| x.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(msg);
        }
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid Router JSON: {e}"))
    }

    pub async fn read_projects(&self) -> Result<Vec<Value>, String> {
        let val = self.get_json("api/projects").await?;
        val.as_array()
            .cloned()
            .ok_or_else(|| "Invalid project catalog".into())
    }

    pub async fn read_verify_overview(&self) -> Result<Value, String> {
        self.get_json("api/verify/overview").await
    }

    pub async fn read_verify_history(
        &self,
        scope: &str,
        day: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let route = format!(
            "api/verify/history?scope={}&day={}&query={}&offset={offset}&limit={}",
            url_encode(scope),
            url_encode(day),
            url_encode(query),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    pub async fn read_project_queue(
        &self,
        project_key: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let route = format!(
            "api/queue?project={}&offset={offset}&limit={}",
            url_encode(project_key),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    pub async fn read_project_history(
        &self,
        project_key: &str,
        day: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let route = format!(
            "api/history?project={}&category=all&outcome=all&day={}&query={}&offset={offset}&limit={}&slot_details=true",
            url_encode(project_key),
            url_encode(day),
            url_encode(query),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    pub async fn export_csv(&self, project_key: &str) -> Result<String, String> {
        let url = format!("{}/api/export?project={}", self.base_url, url_encode(project_key));
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Router export failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Export returned HTTP {}", resp.status().as_u16()));
        }
        resp.text().await.map_err(|e| e.to_string())
    }

    pub async fn send_control(
        &self,
        instance_id: &str,
        project_key: &str,
        request_id: &str,
        action: &str,
        queue_version: Option<&str>,
        position: Option<i64>,
        queued_only: bool,
    ) -> Result<Value, String> {
        let body = serde_json::json!({
            "instanceId": instance_id,
            "project": project_key,
            "requestId": request_id,
            "action": action,
            "queueVersion": queue_version,
            "position": position,
            "queuedOnly": queued_only,
            "intentId": uuid::Uuid::new_v4().simple().to_string(),
            "issuedAt": Utc::now().timestamp_millis() as f64 / 1000.0,
        });
        let resp = self
            .http
            .post(format!("{}/api/control", self.base_url))
            .header("X-Router-Control", "1")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Control failed: {e}"))?;
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("Control rejected")
                .to_string());
        }
        Ok(val)
    }

    /// Poll a lightweight global Router overview (used every 2s for the taskbar badge and panel).
    pub async fn poll_overview(&self) -> RouterOverview {
        let health = match self.get_json("health").await {
            Ok(v) => v,
            Err(e) => {
                return RouterOverview {
                    available: false,
                    state: "unavailable".into(),
                    error: Some(e),
                    ..Default::default()
                };
            }
        };
        let instance_id = health
            .get("instanceId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let supports_verify = health
            .get("capabilities")
            .and_then(|c| c.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("verify-overview")));

        let (projects_res, verify_res) = tokio::join!(
            self.read_projects(),
            async {
                if supports_verify {
                    self.read_verify_overview().await.ok()
                } else {
                    None
                }
            }
        );

        let projects = match projects_res {
            Ok(p) => p,
            Err(e) => {
                return RouterOverview {
                    available: false,
                    instance_id,
                    state: "unavailable".into(),
                    error: Some(e),
                    ..Default::default()
                };
            }
        };

        // Only fetch per-project views for projects that have pending/running activity (skip confirmed idle direct queues).
        let active_keys: Vec<String> = projects
            .iter()
            .filter(|p| {
                p.get("running").and_then(|v| v.as_bool()).unwrap_or(false)
                    || p.get("pending").and_then(|v| v.as_i64()).unwrap_or(0) > 0
            })
            .filter_map(|p| p.get("key").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();

        let mut active_views = Vec::new();
        let mut editor_queued = 0i64;
        let mut running_count = 0i64;
        for key in active_keys {
            if let Ok(view) = self.get_json(&format!("api/view?project={key}")).await {
                editor_queued += view.get("queuedCount").and_then(|v| v.as_i64()).unwrap_or(0);
                if view.get("current").is_some_and(|c| !c.is_null()) {
                    running_count += 1;
                }
                active_views.push(view);
            }
        }

        let verify_queued = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("queued"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let verify_active = verify_res
            .as_ref()
            .and_then(|v| v.get("active"))
            .and_then(|a| a.as_array())
            .map(|arr| arr.len() as i64)
            .unwrap_or(0);
        let verify_running_slots = verify_res
            .as_ref()
            .and_then(|v| v.get("slots"))
            .and_then(|s| s.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|s| {
                        matches!(
                            s.get("state").and_then(|x| x.as_str()),
                            Some("running" | "busy" | "verifying" | "cleanup" | "leased")
                        )
                    })
                    .count() as i64
            })
            .unwrap_or(0);
        let verify_running = verify_active.max(verify_running_slots);

        let total_queued = editor_queued + verify_queued;
        let total_running = running_count + verify_running;
        let state = if total_running > 0 {
            "running"
        } else if total_queued > 0 {
            "queued"
        } else {
            "idle"
        };

        RouterOverview {
            available: true,
            instance_id,
            observed_at: Some(Utc::now()),
            state: state.into(),
            queued_count: total_queued,
            verify_queued_count: verify_queued,
            running_count: total_running,
            projects,
            active_views,
            verify_overview: verify_res,
            error: None,
        }
    }
}

pub fn is_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
