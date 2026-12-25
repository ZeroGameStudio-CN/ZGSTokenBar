use std::collections::BTreeMap;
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

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouterDayBucket {
    pub date: String,
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub dispatched_count: i64,
    pub measured_count: i64,
    pub occupied_seconds: f64,
    pub execution_seconds: f64,
    pub cleanup_seconds: f64,
    pub editor_active_seconds: f64,
    pub router_overhead_seconds: f64,
    pub non_editor_script_seconds: f64,
    pub unmeasured_seconds: f64,
    pub zero_editor_script_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RouterDurationSummary {
    pub scope: String, // "today" | "all"
    pub date: Option<String>,
    pub active_days: usize,
    pub total: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub dispatched_count: i64,
    pub measured_count: i64,
    pub occupied_seconds: f64,
    pub avg_occupied_seconds: Option<f64>,
    pub editor_active_seconds: f64,
    pub cleanup_seconds: f64,
    pub other_seconds: f64,
    pub unmeasured_seconds: f64,
    pub zero_editor_script_count: i64,
}

impl RouterDurationSummary {
    pub fn from_days(days: &[RouterDayBucket], scope: &str, today_date: &str) -> Self {
        let is_today = scope.eq_ignore_ascii_case("today");
        let mut acc = RouterDayBucket::default();
        let mut active_days = 0usize;
        for d in days {
            if is_today && d.date != today_date {
                continue;
            }
            if d.total > 0 || d.occupied_seconds > 0.0 {
                active_days += 1;
            }
            acc.merge_from(d);
        }
        let occupied = acc.occupied_seconds.max(0.0);
        let overhead = acc.router_overhead_seconds.max(0.0);
        let cleanup = acc.cleanup_seconds.clamp(0.0, overhead);
        let other = (overhead - cleanup).max(0.0) + acc.non_editor_script_seconds.max(0.0);
        let editor = acc.editor_active_seconds.max(0.0);
        let known = editor + cleanup + other;
        let unmeasured = acc
            .unmeasured_seconds
            .max(0.0)
            .max((occupied - known).max(0.0));
        let avg = if acc.dispatched_count > 0 && occupied > 0.0 {
            Some(occupied / acc.dispatched_count as f64)
        } else {
            None
        };
        Self {
            scope: if is_today { "today".into() } else { "all".into() },
            date: is_today.then(|| today_date.to_string()),
            active_days,
            total: acc.total,
            completed: acc.completed,
            failed: acc.failed,
            cancelled: acc.cancelled,
            dispatched_count: acc.dispatched_count,
            measured_count: acc.measured_count,
            occupied_seconds: occupied,
            avg_occupied_seconds: avg,
            editor_active_seconds: editor,
            cleanup_seconds: cleanup,
            other_seconds: other,
            unmeasured_seconds: unmeasured,
            zero_editor_script_count: acc.zero_editor_script_count,
        }
    }
}

impl RouterDayBucket {
    pub fn from_json(v: &Value) -> Option<Self> {
        let date = v.get("date").and_then(|x| x.as_str())?.trim();
        if date.is_empty() {
            return None;
        }
        let counts = v.get("counts");
        let dur = v.get("durations");
        let num = |obj: Option<&Value>, k: &str| -> f64 {
            obj.and_then(|o| o.get(k))
                .and_then(|x| x.as_f64())
                .filter(|f| f.is_finite() && *f >= 0.0)
                .unwrap_or(0.0)
        };
        let int = |obj: Option<&Value>, k: &str| -> i64 {
            obj.and_then(|o| o.get(k))
                .and_then(|x| x.as_i64())
                .unwrap_or(0)
                .max(0)
        };
        Some(Self {
            date: date.to_string(),
            total: v.get("total").and_then(|x| x.as_i64()).unwrap_or(0).max(0),
            completed: int(counts, "completed"),
            failed: int(counts, "failed"),
            cancelled: int(counts, "cancelled"),
            dispatched_count: int(dur, "dispatchedCount"),
            measured_count: int(dur, "measuredCount"),
            occupied_seconds: num(dur, "occupiedSeconds"),
            execution_seconds: num(dur, "executionSeconds"),
            cleanup_seconds: num(dur, "cleanupSeconds"),
            editor_active_seconds: num(dur, "editorActiveSeconds"),
            router_overhead_seconds: num(dur, "routerOverheadSeconds"),
            non_editor_script_seconds: num(dur, "nonEditorScriptSeconds"),
            unmeasured_seconds: num(dur, "unmeasuredSeconds"),
            zero_editor_script_count: int(dur, "zeroEditorScriptCount"),
        })
    }

    pub fn merge_from(&mut self, other: &Self) {
        self.total += other.total;
        self.completed += other.completed;
        self.failed += other.failed;
        self.cancelled += other.cancelled;
        self.dispatched_count += other.dispatched_count;
        self.measured_count += other.measured_count;
        self.occupied_seconds += other.occupied_seconds;
        self.execution_seconds += other.execution_seconds;
        self.cleanup_seconds += other.cleanup_seconds;
        self.editor_active_seconds += other.editor_active_seconds;
        self.router_overhead_seconds += other.router_overhead_seconds;
        self.non_editor_script_seconds += other.non_editor_script_seconds;
        self.unmeasured_seconds += other.unmeasured_seconds;
        self.zero_editor_script_count += other.zero_editor_script_count;
    }
}

/// Extract `days` duration buckets from a `/api/verify/history` or `/api/history` response.
pub fn parse_history_days(payload: &Value) -> Vec<RouterDayBucket> {
    payload
        .get("days")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(RouterDayBucket::from_json).collect())
        .unwrap_or_default()
}

/// Merge disjoint per-day duration buckets (e.g., Verify Pool + Direct Core projects),
/// sorted newest date first.
pub fn merge_history_days(sources: &[Vec<RouterDayBucket>]) -> Vec<RouterDayBucket> {
    let mut by_date: BTreeMap<String, RouterDayBucket> = BTreeMap::new();
    for src in sources {
        for d in src {
            let entry = by_date.entry(d.date.clone()).or_insert_with(|| RouterDayBucket {
                date: d.date.clone(),
                ..Default::default()
            });
            entry.merge_from(d);
        }
    }
    by_date.into_values().rev().collect()
}

/// Resolve the Verify Router `/api/verify/history?scope=...` query value for a selected project/slot.
pub fn resolve_verify_history_scope(
    projects: &[Value],
    project_key: &str,
    slot_id: Option<&str>,
) -> String {
    if let Some(sid) = slot_id.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("slot:{sid}");
    }
    if project_key.is_empty() || project_key.eq_ignore_ascii_case("all") {
        return "all".into();
    }
    if let Some(proj) = projects
        .iter()
        .find(|p| p.get("key").and_then(|v| v.as_str()) == Some(project_key))
    {
        if let Some(slot) = proj
            .get("verifySlotId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("slot:{slot}");
        }
        if let Some(path) = proj
            .get("projectPath")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("primary:{}", path.replace('\\', "/"));
        }
        if let Some(name) = proj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("project:{name}");
        }
    }
    "all".into()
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
    #[serde(default)]
    pub history_days: Vec<RouterDayBucket>,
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
        let norm_scope = if scope.trim().is_empty() { "all" } else { scope.trim() };
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let route = format!(
            "api/verify/history?scope={}&day={}&query={}&offset={offset}&limit={}",
            url_encode(norm_scope),
            url_encode(norm_day),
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
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let route = format!(
            "api/history?project={}&category=all&outcome=all&day={}&query={}&offset={offset}&limit={}&slot_details=true",
            url_encode(project_key),
            url_encode(norm_day),
            url_encode(query),
            limit.clamp(1, 100)
        );
        self.get_json(&route).await
    }

    /// Fetch and merge all per-day slot occupation buckets from Verify Router v5 and Direct Core
    /// projects with recorded history (`limit=1` keeps payload tiny while returning full `days`).
    pub async fn fetch_all_history_days(
        &self,
        projects: &[Value],
        supports_verify: bool,
    ) -> Vec<RouterDayBucket> {
        let mut sources: Vec<Vec<RouterDayBucket>> = Vec::new();
        if supports_verify {
            if let Ok(v) = self.read_verify_history("all", "all", "", 0, 1).await {
                let days = parse_history_days(&v);
                if !days.is_empty() {
                    sources.push(days);
                }
            }
        }
        let recorded_keys: Vec<String> = projects
            .iter()
            .filter(|p| p.get("recorded").and_then(|v| v.as_i64()).unwrap_or(0) > 0)
            .filter_map(|p| p.get("key").and_then(|v| v.as_str()).map(String::from))
            .take(16)
            .collect();
        for key in recorded_keys {
            let route = format!(
                "api/history?project={}&category=all&outcome=all&day=all&query=&offset=0&limit=1&slot_details=false",
                url_encode(&key)
            );
            if let Ok(v) = self.get_json(&route).await {
                let days = parse_history_days(&v);
                if !days.is_empty() {
                    sources.push(days);
                }
            }
        }
        merge_history_days(&sources)
    }

    /// Fetch scoped history items + merged per-day duration buckets for a selected project/slot.
    pub async fn fetch_scoped_history(
        &self,
        projects: &[Value],
        supports_verify: bool,
        project_key: &str,
        slot_id: Option<&str>,
        day: &str,
        limit: usize,
    ) -> (Vec<Value>, usize, Vec<RouterDayBucket>) {
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let has_slot = slot_id.is_some_and(|s| !s.trim().is_empty());
        let is_all_proj = project_key.is_empty() || project_key.eq_ignore_ascii_case("all");
        let verify_scope = resolve_verify_history_scope(projects, project_key, slot_id);

        let verify_fut = async {
            if supports_verify {
                self.read_verify_history(&verify_scope, norm_day, "", 0, limit)
                    .await
                    .ok()
            } else {
                None
            }
        };
        let direct_fut = async {
            if !has_slot && !is_all_proj {
                self.read_project_history(project_key, norm_day, "", 0, limit)
                    .await
                    .ok()
            } else {
                None
            }
        };
        let (verify_val, direct_val) = tokio::join!(verify_fut, direct_fut);

        let mut sources: Vec<Vec<RouterDayBucket>> = Vec::new();
        let mut items: Vec<Value> = Vec::new();
        let mut total = 0usize;

        if let Some(ref v) = verify_val {
            let d = parse_history_days(v);
            if !d.is_empty() {
                sources.push(d);
            }
            if let Some(arr) = v.get("items").and_then(|x| x.as_array()) {
                items.extend(arr.iter().cloned());
            }
            total += v
                .get("total")
                .and_then(|x| x.as_u64())
                .map(|n| n as usize)
                .unwrap_or(0);
        }
        if let Some(ref d_val) = direct_val {
            let d = parse_history_days(d_val);
            if !d.is_empty() {
                sources.push(d);
            }
            if let Some(arr) = d_val
                .get("items")
                .or_else(|| d_val.get("records"))
                .and_then(|x| x.as_array())
            {
                items.extend(arr.iter().cloned());
            }
            total += d_val
                .get("total")
                .and_then(|x| x.as_u64())
                .map(|n| n as usize)
                .unwrap_or(0);
        }

        // If viewing global "all" without slot filter, also include direct days for full parity.
        if !has_slot && is_all_proj {
            let direct_days = self.fetch_all_history_days(projects, false).await;
            if !direct_days.is_empty() {
                sources.push(direct_days);
            }
        }

        // Sort merged items newest first by createdAt/finishedAt/updatedAt
        items.sort_by(|a, b| {
            let ts = |v: &Value| {
                v.get("finishedAt")
                    .or_else(|| v.get("createdAt"))
                    .or_else(|| v.get("updatedAt"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
            };
            ts(b).total_cmp(&ts(a))
        });
        items.truncate(limit);
        let merged_days = merge_history_days(&sources);
        let final_total = total.max(items.len());
        (items, final_total, merged_days)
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
            history_days: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_history_days_combines_verify_and_direct_durations() {
        let verify_payload = json!({
            "days": [
                {
                    "date": "2026-12-25",
                    "total": 100,
                    "counts": { "completed": 60, "failed": 30, "cancelled": 10 },
                    "durations": {
                        "dispatchedCount": 90,
                        "measuredCount": 80,
                        "occupiedSeconds": 36000.0,
                        "executionSeconds": 36000.0,
                        "cleanupSeconds": 0.0,
                        "editorActiveSeconds": 20000.0,
                        "routerOverheadSeconds": 12000.0,
                        "nonEditorScriptSeconds": 0.0,
                        "unmeasuredSeconds": 4000.0,
                        "zeroEditorScriptCount": 0
                    }
                }
            ]
        });
        let direct_payload = json!({
            "days": [
                {
                    "date": "2026-12-25",
                    "total": 20,
                    "counts": { "completed": 15, "failed": 5, "cancelled": 0 },
                    "durations": {
                        "dispatchedCount": 10,
                        "measuredCount": 10,
                        "occupiedSeconds": 4000.0,
                        "executionSeconds": 3200.0,
                        "cleanupSeconds": 800.0,
                        "editorActiveSeconds": 2000.0,
                        "routerOverheadSeconds": 1500.0,
                        "nonEditorScriptSeconds": 100.0,
                        "unmeasuredSeconds": 400.0,
                        "zeroEditorScriptCount": 1
                    }
                },
                {
                    "date": "2026-12-24",
                    "total": 50,
                    "counts": { "completed": 40, "failed": 10, "cancelled": 0 },
                    "durations": {
                        "dispatchedCount": 50,
                        "measuredCount": 50,
                        "occupiedSeconds": 10000.0,
                        "executionSeconds": 10000.0,
                        "cleanupSeconds": 0.0,
                        "editorActiveSeconds": 6000.0,
                        "routerOverheadSeconds": 4000.0,
                        "nonEditorScriptSeconds": 0.0,
                        "unmeasuredSeconds": 0.0,
                        "zeroEditorScriptCount": 0
                    }
                }
            ]
        });

        let merged = merge_history_days(&[
            parse_history_days(&verify_payload),
            parse_history_days(&direct_payload),
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].date, "2026-12-25");
        assert_eq!(merged[1].date, "2026-12-24");

        let today = RouterDurationSummary::from_days(&merged, "today", "2026-12-25");
        assert_eq!(today.total, 120);
        assert_eq!(today.dispatched_count, 100);
        assert!((today.occupied_seconds - 40000.0).abs() < 0.01);
        assert!((today.avg_occupied_seconds.unwrap() - 400.0).abs() < 0.01);
        assert!((today.editor_active_seconds - 22000.0).abs() < 0.01);
        assert!((today.cleanup_seconds - 800.0).abs() < 0.01);
        // other = (13500 - 800) + 100 = 12800
        assert!((today.other_seconds - 12800.0).abs() < 0.01);
        assert!((today.unmeasured_seconds - 4400.0).abs() < 0.01);

        let all = RouterDurationSummary::from_days(&merged, "all", "2026-12-25");
        assert_eq!(all.active_days, 2);
        assert_eq!(all.total, 170);
        assert!((all.occupied_seconds - 50000.0).abs() < 0.01);
    }

    #[test]
    fn resolve_verify_history_scope_prefers_slot_then_primary_path() {
        let projects = vec![
            json!({
                "key": "k_primary",
                "name": "POB",
                "projectPath": "D:\\unity\\projects\\POB",
                "verifySlotId": null
            }),
            json!({
                "key": "k_slot",
                "name": "POB_Headless",
                "projectPath": "D:\\unity\\projects\\_workspaces\\POB_Headless",
                "verifySlotId": "POB_Headless"
            }),
        ];
        assert_eq!(resolve_verify_history_scope(&projects, "all", None), "all");
        assert_eq!(
            resolve_verify_history_scope(&projects, "all", Some("POB_M5_Verify_01")),
            "slot:POB_M5_Verify_01"
        );
        assert_eq!(
            resolve_verify_history_scope(&projects, "k_slot", None),
            "slot:POB_Headless"
        );
        assert_eq!(
            resolve_verify_history_scope(&projects, "k_primary", None),
            "primary:D:/unity/projects/POB"
        );
    }
}
