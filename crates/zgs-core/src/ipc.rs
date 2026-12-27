use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

pub const API_SCHEMA_VERSION: i32 = 1;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiRequestEnvelope {
    pub schema_version: i32,
    pub request_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiResponseEnvelope {
    pub schema_version: i32,
    pub request_id: String,
    pub ok: bool,
    pub result: Option<Value>,
    pub error: Option<PluginError>,
}

impl ApiResponseEnvelope {
    pub fn ok(request_id: String, result: Value) -> Self {
        Self {
            schema_version: API_SCHEMA_VERSION,
            request_id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(request_id: String, code: &str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            schema_version: API_SCHEMA_VERSION,
            request_id,
            ok: false,
            result: None,
            error: Some(PluginError {
                code: code.to_string(),
                message: message.into(),
                retryable,
                details: None,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowInspection {
    #[serde(flatten)]
    pub diagnostics: std::collections::BTreeMap<String, serde_json::Value>,
    pub running: bool,
    pub process_id: u32,
    pub executable: Option<String>,
    pub responsive: bool,
    pub bounds: UiBounds,
    pub topmost: bool,
    pub dpi: u32,
    pub build_id: Option<String>,
    pub runtime: String,
    pub data_directory: String,
    pub taskbar_docked: bool,
    pub visible: bool,
    pub native_window_handle: Option<isize>,
    pub native_visible: Option<bool>,
    pub embedded_in_taskbar: bool,
    pub taskbar_embed_status: String,
    pub taskbar_last_embed_failure: Option<String>,
    pub remote_session: bool,
    pub observed_output_tokens_per_second: Option<f64>,
    pub output_rate_captured_at: Option<DateTime<Utc>>,
    pub recorded_response_at: Option<DateTime<Utc>>,
    pub measured_output_tokens_per_second: f64,
    #[serde(default)]
    pub estimated_output_tokens_per_second: f64,
    pub output_rate_window_seconds: i64,
    pub generating_session_count: usize,
    pub tools_session_count: usize,
    #[serde(default)]
    pub active_models: Vec<crate::rate::ActiveModelCount>,
    pub network_receive_bytes_per_second: Option<f64>,
    pub network_send_bytes_per_second: Option<f64>,
    pub network_interface_count: usize,
    pub network_received_total_bytes: Option<i64>,
    pub network_sent_total_bytes: Option<i64>,
    pub network_total_bytes: Option<i64>,
    pub displayed_token_total: i64,
    #[serde(default)]
    pub preview: serde_json::Value,
    pub settings_visible: bool,
    pub router_visible: bool,
    pub router_project_key: String,
    pub displayed_router_queued_count: Option<i64>,
    pub displayed_router_state: Option<String>,
    pub visible_codex_account_count: usize,
    pub dock_account_counts: BTreeMap<String, usize>,
    pub recent_conversation_count: usize,
    pub conversation_scanned_bytes: u64,
    pub latest_turn_output_tokens_per_second: Option<f64>,
    pub conversation_live_rate_total: Option<f64>,
    pub conversation_live_rate_count: usize,
    pub usage_breakdown_period: String,
    pub usage_activity_grain: String,
    pub usage_selected_provider: String,
    pub usage_board_light_theme: bool,
    pub router_history_scope: String,
}

pub fn current_session_pipe_name() -> String {
    use crate::paths::{AppPaths, normalize_cmp, sha256_hex};
    let sid = current_windows_session_id();
    let base = format!(r"\\.\pipe\ZGSTokenBar.v1.s{sid}");
    let paths = AppPaths::resolve();
    if paths.isolated_data_root {
        // Never fall back to the desktop pipe for a different data root.
        let root = std::path::absolute(&paths.data_dir).unwrap_or(paths.data_dir);
        let id = sha256_hex(normalize_cmp(&root).as_bytes());
        format!("{base}.data.{}", &id[..24])
    } else {
        base
    }
}

fn current_windows_session_id() -> u32 {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(dw_process_id: u32, p_session_id: *mut u32) -> i32;
    }
    let mut sid = 0u32;
    unsafe {
        let pid = GetCurrentProcessId();
        let _ = ProcessIdToSessionId(pid, &mut sid);
    }
    sid
}

async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    let mut read = 0;
    while read < 4 {
        let n = reader.read(&mut len_buf[read..]).await?;
        if n == 0 {
            if read == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated header"));
        }
        read += n;
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid frame length"));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    writer.write_all(&len_bytes).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

/// Client invocation over current-session Named Pipe (exact binary wire match with .NET CLI/App!).
pub async fn invoke_pipe(
    pipe_name: &str,
    request: &ApiRequestEnvelope,
    timeout: Duration,
) -> ApiResponseEnvelope {
    let req_id = request.request_id.clone();
    let res = tokio::time::timeout(timeout, async {
        let mut client = ClientOptions::new().open(pipe_name)?;
        let req_bytes = serde_json::to_vec(request)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_frame(&mut client, &req_bytes).await?;
        let resp_bytes = read_frame(&mut client)
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "empty response"))?;
        serde_json::from_slice::<ApiResponseEnvelope>(&resp_bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    })
    .await;

    match res {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) => ApiResponseEnvelope::err(req_id, "app_not_running", "ZGSTokenBar is not running.", true),
        Err(_) => ApiResponseEnvelope::err(req_id, "timeout", "Operation timed out.", true),
    }
}

/// Start async Named Pipe server dispatching each JSON request to `handler`.
pub fn spawn_pipe_server<F, Fut>(pipe_name: String, handler: F)
where
    F: Fn(ApiRequestEnvelope) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ApiResponseEnvelope> + Send + 'static,
{
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        let mut first = true;
        loop {
            let server = ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .in_buffer_size(65_536)
                .out_buffer_size(65_536)
                .create(&pipe_name);
            let mut server = match server {
                Ok(s) => {
                    first = false;
                    s
                }
                Err(_) => {
                    first = false;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if server.connect().await.is_err() {
                continue;
            }
            let h = handler.clone();
            tokio::spawn(async move {
                let Ok(Ok(Some(bytes))) =
                    tokio::time::timeout(Duration::from_secs(5), read_frame(&mut server)).await
                else {
                    return;
                };
                let resp = match serde_json::from_slice::<ApiRequestEnvelope>(&bytes) {
                    Ok(req) if req.schema_version == API_SCHEMA_VERSION => h(req).await,
                    Ok(req) => ApiResponseEnvelope::err(
                        req.request_id,
                        "api_version_unsupported",
                        "Unsupported API schema version.",
                        false,
                    ),
                    Err(_) => ApiResponseEnvelope::err(
                        "invalid".into(),
                        "invalid_request",
                        "Request frame is invalid.",
                        false,
                    ),
                };
                if let Ok(out) = serde_json::to_vec(&resp) {
                    let _ = tokio::time::timeout(Duration::from_secs(5), write_frame(&mut server, &out)).await;
                }
            });
        }
    });
}
