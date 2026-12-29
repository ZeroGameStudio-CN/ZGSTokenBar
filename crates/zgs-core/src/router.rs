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
pub struct RouterHistoryMeta {
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub overlap_saved_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ready_to_dispatch_seconds: Option<f64>,
    #[serde(default)]
    pub groups: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouterOverview {
    pub available: bool,
    #[serde(default)]
    pub stale: bool,
    pub instance_id: String,
    pub observed_at: Option<DateTime<Utc>>,
    pub state: String, // "running" | "queued" | "cleanup" | "idle" | "unavailable"
    #[serde(default)]
    pub attention: bool,
    pub queued_count: i64,
    pub verify_queued_count: i64,
    pub running_count: i64,
    pub projects: Vec<Value>,
    pub active_views: Vec<Value>,
    #[serde(default)]
    pub direct_queued: Vec<Value>,
    pub verify_overview: Option<Value>,
    #[serde(default)]
    pub history_days: Vec<RouterDayBucket>,
    pub error: Option<String>,
}

/// Extract active direct-core request metadata from an `api/view?project=<key>` payload.
/// Live Direct Core places active job fields (`requestId`, `task`, `headline`, `startedAt`, `editorWindow`)
/// at the top level of the view object, while older versions nested them under `current`.
pub fn direct_view_active_request(view: &Value) -> Option<&Value> {
    if let Some(cur) = view.get("current").filter(|c| c.is_object()) {
        return Some(cur);
    }
    let has_req = view
        .get("requestId")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let has_busy_state = view
        .get("state")
        .and_then(|v| v.as_str())
        .is_some_and(|s| matches!(s, "running" | "busy" | "cleanup" | "stopping"));
    if has_req || has_busy_state {
        Some(view)
    } else {
        None
    }
}

/// Verify snapshots contain both live submissions and older cases awaiting review.
/// Project clocks once for the native preview, management panel and read-only CLI.
/// Keep the raw records (including unresolved cases) available for diagnostics.
pub fn stamp_verify_clocks(overview: &mut Value, now: f64) {
    let Some(obj) = overview.as_object_mut() else { return };
    if let Some(mut slots) = obj.remove("slots") {
        let active = obj.get("active").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        for slot in slots.as_array_mut().into_iter().flatten().filter(|s| s.is_object()) {
            slot["currentLease"] = current_lease(slot, active, now).unwrap_or(Value::Null);
        }
        obj.insert("slots".into(), slots);
    }
    if let Some(queue) = obj.get_mut("queued").and_then(Value::as_array_mut) {
        for row in queue.iter_mut().filter(|row| row.is_object()) {
            let from = queue_since(row);
            row["queueSince"] = serde_json::json!(from);
            row["queueSeconds"] = serde_json::json!(from.map(|t| (now - t).max(0.)));
        }
    }
}

fn timestamp(v: &Value) -> Option<f64> {
    let seconds = match v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()) {
        Some(n) if n > 1e12 => n / 1000.,
        Some(n) => n,
        None => DateTime::parse_from_rfc3339(v.as_str()?.trim()).ok()?.timestamp_millis() as f64 / 1000.,
    };
    (seconds.is_finite() && seconds > 0.).then_some(seconds)
}

pub fn direct_started_at(row: &Value) -> Option<f64> {
    timestamp(&row["startedAt"]).or_else(|| timestamp(&row["leasedAt"]))
}

pub fn queue_since(row: &Value) -> Option<f64> {
    ["queuedAt", "createdAt", "submittedAt"].iter().find_map(|key| timestamp(&row[*key]))
}

fn live_submission(row: &Value) -> bool {
    row.is_object() && row["finishedAt"].is_null() && row["outcome"].is_null()
        && !matches!(row["phase"].as_str(), Some("queued" | "blocked_needs_operator" | "completed"
            | "failed_reclaimed" | "failed" | "cancelled" | "superseded"))
}

fn current_lease(slot: &Value, active: &[Value], now: f64) -> Option<Value> {
    if !matches!(slot["state"].as_str(), Some("leased" | "running" | "verifying" | "busy")) {
        return None;
    }
    let sid = slot["slotId"].as_str().filter(|s| !s.trim().is_empty())?;
    let id = slot["leaseSubmissionId"].as_str().filter(|s| !s.trim().is_empty())?;
    // An active row is optional during claim/release. Never guess by slot name
    // or use an old attempt's start, the last heartbeat, or package affinity.
    let index = active.iter().position(|a| a["id"] == id && a["slotId"] == sid && live_submission(a));
    let job = index.map(|i| &active[i]);
    let since = timestamp(&slot["leasedAt"]).or_else(|| job.and_then(|a| timestamp(&a["startedAt"])));
    let waited = since.zip(job.and_then(queue_since)).and_then(|(start, queued)| (start >= queued).then_some(start - queued));
    Some(serde_json::json!({
        "submissionId": id, "activeIndex": index,
        "occupiedSince": since, "occupiedSeconds": since.map(|t| (now - t).max(0.)),
        "queueSeconds": waited,
    }))
}

pub fn verify_running_count(v: &Value) -> i64 {
    match v["slots"].as_array() {
        Some(slots) => slots.iter().filter(|s| s["currentLease"].is_object()).count() as i64,
        None => v["active"].as_array().into_iter().flatten().filter(|a| live_submission(a)).count() as i64,
    }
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

    async fn read_body_bounded(
        mut resp: reqwest::Response,
        max_bytes: usize,
        too_large_msg: &str,
    ) -> Result<Vec<u8>, String> {
        if let Some(len) = resp.content_length()
            && len > max_bytes as u64
        {
            return Err(too_large_msg.to_string());
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Router read failed: {e}"))?
        {
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(too_large_msg.to_string());
            }
            if out.try_reserve(chunk.len()).is_err() {
                return Err("Router allocation failed".into());
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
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
        let bytes = Self::read_body_bounded(resp, 4 * 1024 * 1024, "Router response too large").await?;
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
        let mut overview = self.get_json("api/verify/overview").await?;
        stamp_verify_clocks(&mut overview, Utc::now().timestamp_millis() as f64 / 1000.);
        Ok(overview)
    }

    pub async fn read_verify_history(
        &self,
        scope: &str,
        day: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        self.read_verify_history_filtered(scope, day, "all", "all", query, offset, limit)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_verify_history_filtered(
        &self,
        scope: &str,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let norm_scope = if scope.trim().is_empty() { "all" } else { scope.trim() };
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let norm_cat = if category.trim().is_empty() { "all" } else { category.trim() };
        let norm_out = if outcome.trim().is_empty() { "all" } else { outcome.trim() };
        let route = format!(
            "api/verify/history?scope={}&day={}&category={}&outcome={}&query={}&offset={offset}&limit={}",
            url_encode(norm_scope),
            url_encode(norm_day),
            url_encode(norm_cat),
            url_encode(norm_out),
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
        self.read_project_history_filtered(project_key, day, "all", "all", query, offset, limit)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn read_project_history_filtered(
        &self,
        project_key: &str,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let norm_cat = if category.trim().is_empty() { "all" } else { category.trim() };
        let norm_out = if outcome.trim().is_empty() { "all" } else { outcome.trim() };
        let route = format!(
            "api/history?project={}&category={}&outcome={}&day={}&query={}&offset={offset}&limit={}&slot_details=true",
            url_encode(project_key),
            url_encode(norm_cat),
            url_encode(norm_out),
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

    /// Fetch scoped history items + merged per-day duration buckets + parallel-overlap/group metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_scoped_history_filtered(
        &self,
        projects: &[Value],
        supports_verify: bool,
        project_key: &str,
        slot_id: Option<&str>,
        day: &str,
        category: &str,
        outcome: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> (Vec<Value>, usize, Vec<RouterDayBucket>, RouterHistoryMeta) {
        let norm_day = if day.trim().is_empty() { "all" } else { day.trim() };
        let has_slot = slot_id.is_some_and(|s| !s.trim().is_empty());
        let is_all_proj = project_key.is_empty() || project_key.eq_ignore_ascii_case("all");
        let verify_scope = resolve_verify_history_scope(projects, project_key, slot_id);

        // Cursor per server. Only consume a row when it wins the merge.
        // Applying the global offset to each server independently drops rows.
        #[derive(Default)]
        struct Cursor<'a> {
            project: Option<(&'a str, &'a str)>,
            read: usize,
            total: Option<usize>,
            rows: std::collections::VecDeque<Value>,
        }
        let mut cursors = Vec::new();
        if supports_verify {
            cursors.push(Cursor::default());
        }
        if !has_slot {
            if is_all_proj {
                let mut seen = std::collections::HashSet::new();
                for p in projects {
                    if p["recorded"].as_u64() == Some(0) {
                        continue;
                    }
                    let Some(key) = p["key"].as_str().filter(|k| !k.is_empty()) else { continue };
                    if seen.insert(key) {
                        cursors.push(Cursor {
                            project: Some((key, p["name"].as_str().unwrap_or(key))),
                            ..Default::default()
                        });
                    }
                }
            } else {
                cursors.push(Cursor { project: Some((project_key, project_key)), ..Default::default() });
            }
        }
        let mut sources: Vec<Vec<RouterDayBucket>> = Vec::new();
        let mut items: Vec<Value> = Vec::new();
        let mut total = 0usize;
        let mut meta = RouterHistoryMeta::default();

        let mut collect_meta = |v: &Value| {
            let sum = v.get("summary").unwrap_or(v);
            if let Some(ov) = sum
                .get("parallelSavedSeconds")
                .or_else(|| sum.get("overlapSavedSeconds"))
                .or_else(|| sum.get("savedSeconds"))
                .and_then(|x| x.as_f64())
                .filter(|f| f.is_finite() && *f > 0.0)
            {
                meta.overlap_saved_seconds += ov;
            }
            if meta.avg_ready_to_dispatch_seconds.is_none() {
                meta.avg_ready_to_dispatch_seconds = sum
                    .get("avgReadyToDispatchSeconds")
                    .or_else(|| sum.get("readyToDispatchAvgSeconds"))
                    .and_then(|x| x.as_f64())
                    .filter(|f| f.is_finite() && *f >= 0.0);
            }
            if meta.groups.is_empty() {
                if let Some(arr) = v.get("groups").and_then(|g| g.as_array()) {
                    meta.groups = arr.clone();
                }
            }
        };

        let timestamp = |v: &Value| {
            ["finishedAt", "createdAt", "updatedAt"]
                .into_iter()
                .find_map(|key| {
                    let raw = &v[key];
                    raw.as_f64().map(|x| if x > 1e12 { x / 1000. } else { x }).or_else(|| {
                        raw.as_str()
                            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                            .map(|d| d.timestamp_millis() as f64 / 1000.)
                    })
                })
                .unwrap_or_default()
        };
        let mut emitted = 0usize;
        let mut seen = std::collections::HashSet::new();
        let mut incomplete = false;
        let size = limit.clamp(1, 100);
        while items.len() < size {
            for source in &mut cursors {
                if !source.rows.is_empty() || source.total.is_some_and(|n| source.read >= n) {
                    continue;
                }
                let response = match source.project {
                    Some((key, _)) => {
                        self.read_project_history_filtered(
                            key,
                            norm_day,
                            category,
                            outcome,
                            query,
                            source.read,
                            size,
                        )
                        .await
                    }
                    None => {
                        self.read_verify_history_filtered(
                            &verify_scope,
                            norm_day,
                            category,
                            outcome,
                            query,
                            source.read,
                            size,
                        )
                        .await
                    }
                };
                let Ok(page) = response else {
                    source.total = Some(source.read);
                    incomplete = true;
                    continue;
                };
                let rows = page
                    .get("items")
                    .or_else(|| page.get("records"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let count = page["total"].as_u64().map(|x| x as usize).unwrap_or(source.read + rows.len());
                if source.read == 0 {
                    collect_meta(&page);
                    sources.push(parse_history_days(&page));
                    total = total.saturating_add(count.max(rows.len()));
                }
                if rows.is_empty() && source.read < count {
                    incomplete = true;
                }
                source.total = Some(if rows.is_empty() { source.read } else { count });
                source.read += rows.len();
                for mut row in rows.iter().cloned() {
                    if let (Some((key, name)), Some(obj)) = (source.project, row.as_object_mut()) {
                        obj.entry("projectKey").or_insert_with(|| Value::from(key));
                        obj.entry("projectName").or_insert_with(|| Value::from(name));
                    }
                    source.rows.push_back(row);
                }
            }
            let Some((idx, _)) = cursors
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.rows.front().map(|v| (i, timestamp(v))))
                .max_by(|(i, a), (j, b)| a.total_cmp(b).then_with(|| j.cmp(i)))
            else {
                break;
            };
            let Some(row) = cursors[idx].rows.pop_front() else {
                break;
            };
            if let Some(id) = row["id"].as_str().or_else(|| row["requestId"].as_str()).filter(|x| !x.is_empty()) {
                if !seen.insert((idx, id.to_owned())) {
                    total = total.saturating_sub(1);
                    continue;
                }
            }
            if emitted >= offset {
                items.push(row);
            }
            emitted += 1;
        }
        meta.incomplete = incomplete;
        let merged_days = merge_history_days(&sources);
        let final_total = total.max(items.len());
        (items, final_total, merged_days, meta)
    }

    pub async fn fetch_scoped_history(
        &self,
        projects: &[Value],
        supports_verify: bool,
        project_key: &str,
        slot_id: Option<&str>,
        day: &str,
        limit: usize,
    ) -> (Vec<Value>, usize, Vec<RouterDayBucket>) {
        let (items, total, days, _) = self
            .fetch_scoped_history_filtered(
                projects,
                supports_verify,
                project_key,
                slot_id,
                day,
                "all",
                "all",
                "",
                0,
                limit,
            )
            .await;
        (items, total, days)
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
        let bytes = Self::read_body_bounded(resp, 16 * 1024 * 1024, "Router export too large").await?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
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
        self.send_qualified_control(
            instance_id,
            project_key,
            request_id,
            action,
            queue_version,
            position,
            queued_only,
            None,
        )
        .await
    }

    pub async fn send_qualified_control(
        &self,
        instance_id: &str,
        project_key: &str,
        request_id: &str,
        action: &str,
        queue_version: Option<&str>,
        position: Option<i64>,
        queued_only: bool,
        native_stop: Option<&str>,
    ) -> Result<Value, String> {
        let body = serde_json::json!({
            "instanceId": instance_id,
            "project": project_key,
            "requestId": request_id,
            "action": action,
            "queueVersion": queue_version,
            "position": position,
            "queuedOnly": queued_only,
            "nativeStop":native_stop,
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

        let mut partial = supports_verify && verify_res.is_none();
        let mut active_views = Vec::new();
        let mut direct_queued = Vec::new();
        let mut editor_queued = 0i64;
        let mut running_count = 0i64;
        for key in active_keys {
            if let Ok(mut view) = self.get_json(&format!("api/view?project={}", url_encode(&key))).await {
                if let Some(obj) = view.as_object_mut() {
                    obj.entry("projectKey")
                        .or_insert_with(|| Value::String(key.clone()));
                    if !obj.contains_key("projectName") {
                        if let Some(pname) = projects
                            .iter()
                            .find(|p| p.get("key").and_then(|v| v.as_str()) == Some(key.as_str()))
                            .and_then(|p| p.get("name").and_then(|v| v.as_str()))
                        {
                            obj.insert("projectName".into(), Value::String(pname.to_string()));
                        }
                    }
                }
                let qcnt = view.get("queuedCount").and_then(|v| v.as_i64()).unwrap_or(0);
                if direct_view_active_request(&view).is_some() {
                    running_count += 1;
                }
                if qcnt > 0 {
                    let mut offset = 0usize;
                    let mut target_total = qcnt as usize;
                    let mut version = None;
                    while offset < target_total {
                        let Ok(qres) = self.read_project_queue(&key, offset, 100).await else {
                            partial = true;
                            break;
                        };
                        let qver = qres.get("queueVersion").and_then(|v| v.as_str()).map(String::from);
                        if let Some(live_total) = qres.get("total").and_then(|v| v.as_u64()) {
                            let live = live_total as usize;
                            if offset == 0 || version == qver {
                                target_total = live;
                            }
                        }
                        let pname = view.get("projectName").and_then(|v| v.as_str()).unwrap_or(&key).to_string();
                        if let Some(arr) =
                            qres.get("items").or_else(|| qres.get("queue")).and_then(|v| v.as_array())
                        {
                            if offset > 0 && version != qver {
                                partial = true;
                                break;
                            }
                            if arr.is_empty() {
                                if offset < target_total {
                                    partial = true;
                                }
                                break;
                            }
                            offset += arr.len();
                            version = qver.clone();
                            for it in arr {
                                let mut row = it.clone();
                                if let Some(m) = row.as_object_mut() {
                                    m.insert("directQueue".into(), Value::Bool(true));
                                    m.entry("projectKey")
                                        .or_insert_with(|| Value::String(key.clone()));
                                    m.entry("projectName")
                                        .or_insert_with(|| Value::String(pname.clone()));
                                    if let Some(qv) = &qver {
                                        m.entry("queueVersion")
                                            .or_insert_with(|| Value::String(qv.clone()));
                                    }
                                }
                                direct_queued.push(row);
                            }
                        } else {
                            partial = true;
                            break;
                        }
                    }
                    editor_queued += target_total as i64;
                } else {
                    editor_queued += qcnt;
                }
                active_views.push(view);
            } else {
                partial = true;
            }
        }

        let verify_queued = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("queued"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let verify_running = verify_res.as_ref().map_or(0, verify_running_count);
        let mut verify_cleanup_slots = 0;
        let mut verify_attention_slots = 0;
        if let Some(slots) = verify_res.as_ref().and_then(|v| v["slots"].as_array()) {
            for slot in slots {
                match slot["state"].as_str() {
                    Some("cleanup" | "reclaiming" | "recovering") => verify_cleanup_slots += 1,
                    Some("dirty_blocked" | "offline") => verify_attention_slots += 1,
                    _ => {}
                }
            }
        }
        let blocked_cnt = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("blockedSlots"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let primary_alerts = verify_res
            .as_ref()
            .and_then(|v| v.get("counts"))
            .and_then(|c| c.get("primaryAlerts"))
            .and_then(|q| q.as_i64())
            .unwrap_or(0);
        let attention = verify_attention_slots > 0 || blocked_cnt > 0 || primary_alerts > 0;

        let total_queued = editor_queued + verify_queued;
        let total_running = running_count + verify_running;
        let state = if total_running > 0 {
            "running"
        } else if verify_cleanup_slots > 0 {
            "cleanup"
        } else if total_queued > 0 {
            "queued"
        } else {
            "idle"
        };

        RouterOverview {
            available: true,
            stale: partial,
            instance_id,
            observed_at: Some(Utc::now()),
            state: if partial { "unknown".into() } else { state.into() },
            attention: attention || partial,
            queued_count: total_queued,
            verify_queued_count: verify_queued,
            running_count: total_running,
            projects,
            active_views,
            direct_queued,
            verify_overview: verify_res,
            history_days: Vec::new(),
            error: partial.then(|| "Incomplete Router snapshot".to_string()),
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
    fn verify_clocks_bind_only_the_current_attempt_and_separate_queue_wait() {
        let mut v = json!({
            "slots":[
                {"slotId":"v1","state":"leased","leaseSubmissionId":"b","leasedAt":1700000000000i64},
                {"slotId":"v2","state":"clean","leasedAt":1,"updatedAt":50,"pkgAffinity":{"taskId":"old"}},
                {"slotId":"v3","state":"reclaiming","leaseSubmissionId":"maint:1","leasedAt":1},
                {"slotId":"v4","state":"leased","leaseSubmissionId":"new","leasedAt":1699999999},
                {"slotId":"v5","state":"dirty_blocked","leaseSubmissionId":"held","leasedAt":100},
                {"slotId":"v6","state":"offline","updatedAt":200}],
            "active":[
                {"slotId":"v1","id":"old","phase":"blocked_needs_operator","startedAt":100},
                {"slotId":"v2","id":"b","phase":"verifying","startedAt":10},
                {"slotId":"v1","id":"b","phase":"verifying","createdAt":1699999400,"startedAt":1699998800},
                {"slotId":"v1","id":"prev","phase":"blocked_needs_operator","startedAt":200},
                {"slotId":"v4","id":"new","phase":"blocked_needs_operator","startedAt":123}],
            "queued":[{"createdAt":1699999990,"startedAt":1,"updatedAt":2},
                      {"queuedAt":"2023-11-14T22:13:20Z","createdAt":1},{"updatedAt":123}]
        });
        stamp_verify_clocks(&mut v, 1700000012.);
        assert_eq!(verify_running_count(&v), 2);
        let a=&v["slots"][0]["currentLease"];
        assert_eq!(a["activeIndex"],2);
        assert_eq!(a["occupiedSeconds"],12.);
        assert_eq!(a["queueSeconds"],600.);
        assert_eq!(v["active"].as_array().unwrap().len(),5);
        for i in [1,2,4,5] { assert!(v["slots"][i]["currentLease"].is_null()); }
        let orphan=&v["slots"][3]["currentLease"];
        assert!(orphan["activeIndex"].is_null() && orphan["queueSeconds"].is_null());
        assert_eq!(orphan["occupiedSeconds"],13.);
        assert_eq!(v["queued"][0]["queueSeconds"],22.);
        assert_eq!(v["queued"][1]["queueSeconds"],12.);
        assert!(v["queued"][2]["queueSeconds"].is_null());
        v["slots"][0]["state"]=json!("clean");
        stamp_verify_clocks(&mut v,1700000022.);
        assert_eq!(verify_running_count(&v),1);
        assert!(v["slots"][0]["currentLease"].is_null());
        assert_eq!(v["queued"][0]["queueSeconds"],32.);
    }

    #[test]
    fn missing_lease_clock_never_falls_back_to_heartbeat_or_submission_creation() {
        let mut v=json!({"slots":[{"slotId":"v","state":"leased","leaseSubmissionId":"b","leasedAt":0,"updatedAt":1}],
                         "active":[{"id":"b","slotId":"v","createdAt":10,"startedAt":90,"phase":"verifying"}]});
        stamp_verify_clocks(&mut v,100.);
        assert_eq!(v["slots"][0]["currentLease"]["occupiedSeconds"],10.);
        assert_eq!(v["slots"][0]["currentLease"]["queueSeconds"],80.);
        v["active"][0]["finishedAt"]=json!(98);
        stamp_verify_clocks(&mut v,101.);
        assert!(v["slots"][0]["currentLease"]["occupiedSeconds"].is_null());
        v["slots"][0]["leaseSubmissionId"]=Value::Null;
        stamp_verify_clocks(&mut v,102.);
        assert_eq!(verify_running_count(&v),0);
        assert_eq!(verify_running_count(&json!({"active":[{"phase":"blocked_needs_operator"}]})),0);
    }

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

    #[test]
    fn direct_view_active_request_supports_top_level_and_nested_current() {
        let top = json!({
            "requestId": "req-top-1",
            "toolName": "refresh_assets",
            "projectKey": "pob"
        });
        assert_eq!(
            direct_view_active_request(&top)
                .and_then(|v| v.get("requestId"))
                .and_then(|v| v.as_str()),
            Some("req-top-1")
        );

        let nested = json!({
            "current": {
                "requestId": "req-nested-2",
                "toolName": "run_tests"
            }
        });
        assert_eq!(
            direct_view_active_request(&nested)
                .and_then(|v| v.get("requestId"))
                .and_then(|v| v.as_str()),
            Some("req-nested-2")
        );

        let idle = json!({ "queuedCount": 0, "current": null });
        assert!(direct_view_active_request(&idle).is_none());
    }
}
