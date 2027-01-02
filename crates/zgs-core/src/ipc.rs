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
    use crate::paths::{AppPaths, normalize_abs_cmp, sha256_hex};
    let sid = current_windows_session_id();
    let base = format!(r"\\.\pipe\ZGSTokenBar.v1.s{sid}");
    let paths = AppPaths::resolve();
    if paths.isolated_data_root {
        // Never fall back to the desktop pipe for a different data root.
        let id = sha256_hex(normalize_abs_cmp(&paths.data_dir).as_bytes());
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
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(len)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "IPC frame allocation failed"))?;
    payload.resize(len, 0);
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

const MAX_CONCURRENT_PIPE_HANDLERS: usize = 16;

struct OwnedSecurityDescriptor {
    raw: *mut std::ffi::c_void,
}

// Self-relative Win32 SECURITY_DESCRIPTOR returned by ConvertStringSecurityDescriptorToSecurityDescriptorW
// is read-only after creation and safe to move across threads before LocalFree on Drop.
unsafe impl Send for OwnedSecurityDescriptor {}
unsafe impl Sync for OwnedSecurityDescriptor {}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                let _ = windows::Win32::Foundation::LocalFree(Some(
                    windows::Win32::Foundation::HLOCAL(self.raw),
                ));
            }
        }
    }
}

fn current_user_sid_string() -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertSidToStringSidW(sid: *mut std::ffi::c_void, string_sid: *mut *mut u16) -> i32;
    }

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return None;
        }
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 || needed > 65_536 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid_ptr: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid.0, &mut sid_ptr) == 0 || sid_ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 256 && *sid_ptr.add(len) != 0 {
            len += 1;
        }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_ptr, len));
        let _ = LocalFree(Some(HLOCAL(sid_ptr.cast())));
        (!sid_str.is_empty()).then_some(sid_str)
    }
}

fn build_owner_only_pipe_sd() -> Option<OwnedSecurityDescriptor> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut std::ffi::c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
    }

    let user_sid = current_user_sid_string()?;
    // Protected DACL granting full access only to LocalSystem and the current interactive user SID.
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{user_sid})");
    let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut sd: *mut std::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return None;
    }
    Some(OwnedSecurityDescriptor { raw: sd })
}

fn create_secured_pipe_server(
    pipe_name: &str,
    first: bool,
    sd: Option<&OwnedSecurityDescriptor>,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first)
        .reject_remote_clients(true)
        .in_buffer_size(65_536)
        .out_buffer_size(65_536);
    if let Some(desc) = sd {
        let mut sa = windows::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: desc.raw,
            bInheritHandle: false.into(),
        };
        unsafe {
            opts.create_with_security_attributes_raw(
                pipe_name,
                (&mut sa as *mut windows::Win32::Security::SECURITY_ATTRIBUTES).cast(),
            )
        }
    } else {
        opts.create(pipe_name)
    }
}

/// Client invocation over current-session Named Pipe (exact binary wire match with .NET CLI/App!).
pub async fn invoke_pipe(
    pipe_name: &str,
    request: &ApiRequestEnvelope,
    timeout: Duration,
) -> ApiResponseEnvelope {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    let req_id = request.request_id.clone();
    let res = tokio::time::timeout(timeout, async {
        let mut client = loop {
            match ClientOptions::new().open(pipe_name) {
                Ok(c) => break c,
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                Err(e) => return Err(e),
            }
        };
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
        Ok(Err(e)) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
            ApiResponseEnvelope::err(req_id, "app_not_running", "ZGSTokenBar is not running.", true)
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::InvalidData => ApiResponseEnvelope::err(
            req_id,
            "invalid_response",
            format!("Invalid IPC response: {e}"),
            false,
        ),
        Ok(Err(_)) => {
            ApiResponseEnvelope::err(req_id, "app_not_running", "ZGSTokenBar is not running.", true)
        }
        Err(_) => ApiResponseEnvelope::err(req_id, "timeout", "Operation timed out.", true),
    }
}

fn spawn_pipe_request_handler<F, Fut>(
    mut server: tokio::net::windows::named_pipe::NamedPipeServer,
    permit: tokio::sync::OwnedSemaphorePermit,
    handler: Arc<F>,
) where
    F: Fn(ApiRequestEnvelope) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ApiResponseEnvelope> + Send + 'static,
{
    tokio::spawn(async move {
        let _permit = permit;
        let Ok(Ok(Some(bytes))) =
            tokio::time::timeout(Duration::from_secs(5), read_frame(&mut server)).await
        else {
            return;
        };
        let resp = match serde_json::from_slice::<ApiRequestEnvelope>(&bytes) {
            Ok(req) if req.schema_version == API_SCHEMA_VERSION => handler(req).await,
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

async fn acquire_pipe_server(
    pipe_name: &str,
    sd: Option<&OwnedSecurityDescriptor>,
    sem: &tokio::sync::Semaphore,
) -> tokio::net::windows::named_pipe::NamedPipeServer {
    loop {
        // Require `first_pipe_instance(true)` whenever no in-flight handler holds an instance
        // so we never attach to a pre-existing attacker-created pipe with a permissive DACL.
        let first = sem.available_permits() == MAX_CONCURRENT_PIPE_HANDLERS;
        match create_secured_pipe_server(pipe_name, first, sd) {
            Ok(s) => return s,
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
}

/// Start async Named Pipe server dispatching each JSON request to `handler`.
pub fn spawn_pipe_server<F, Fut>(pipe_name: String, handler: F)
where
    F: Fn(ApiRequestEnvelope) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ApiResponseEnvelope> + Send + 'static,
{
    let handler = Arc::new(handler);
    let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PIPE_HANDLERS));
    tokio::spawn(async move {
        let sd = build_owner_only_pipe_sd();
        let mut server = acquire_pipe_server(&pipe_name, sd.as_ref(), &sem).await;
        loop {
            let connected = server.connect().await;
            // Create the next listening instance BEFORE spawning or dropping the current one
            // so the OS pipe instance count never drops to 0 (preventing spurious
            // ERROR_FILE_NOT_FOUND -> `app_not_running` on concurrent CLI clients).
            let next = create_secured_pipe_server(&pipe_name, false, sd.as_ref()).ok();
            match (connected, next) {
                (Ok(()), Some(next_server)) => {
                    let current = std::mem::replace(&mut server, next_server);
                    if let Ok(permit) = sem.clone().try_acquire_owned() {
                        spawn_pipe_request_handler(current, permit, handler.clone());
                    } else {
                        drop(current);
                    }
                }
                (Err(_), Some(next_server)) => {
                    let current = std::mem::replace(&mut server, next_server);
                    drop(current);
                }
                (Err(_), None) => {
                    if server.disconnect().is_ok() {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                    drop(server);
                    server = acquire_pipe_server(&pipe_name, sd.as_ref(), &sem).await;
                }
                (Ok(()), None) => {
                    if let Ok(permit) = sem.clone().try_acquire_owned() {
                        spawn_pipe_request_handler(server, permit, handler.clone());
                    } else {
                        drop(server);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    server = acquire_pipe_server(&pipe_name, sd.as_ref(), &sem).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn secured_pipe_handles_concurrent_clients_without_busy_failures() {
        let pipe = format!(r"\\.\pipe\ZGSTokenBar.test.{}", uuid::Uuid::new_v4().simple());
        spawn_pipe_server(pipe.clone(), |req| async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            ApiResponseEnvelope::ok(req.request_id, serde_json::json!({ "echo": req.method }))
        });
        tokio::time::sleep(Duration::from_millis(60)).await;

        let mut set = tokio::task::JoinSet::new();
        for i in 0..8 {
            let p = pipe.clone();
            set.spawn(async move {
                let req = ApiRequestEnvelope {
                    schema_version: API_SCHEMA_VERSION,
                    request_id: format!("req-{i}"),
                    method: format!("m.{i}"),
                    params: None,
                };
                invoke_pipe(&p, &req, Duration::from_secs(3)).await
            });
        }
        let mut ok_count = 0usize;
        while let Some(res) = set.join_next().await {
            let env = res.expect("join");
            assert!(env.ok, "unexpected error: {:?}", env.error);
            ok_count += 1;
        }
        assert_eq!(ok_count, 8);
    }

    #[tokio::test]
    async fn rapid_fast_pipe_calls_never_hit_zero_instance_gap() {
        let pipe = format!(r"\\.\pipe\ZGSTokenBar.test.fast.{}", uuid::Uuid::new_v4().simple());
        spawn_pipe_server(pipe.clone(), |req| async move {
            ApiResponseEnvelope::ok(req.request_id, serde_json::json!({ "ok": true }))
        });
        tokio::time::sleep(Duration::from_millis(60)).await;

        // Rapid back-to-back calls (plus brief disconnects) would expose any 0-instance gap as `app_not_running`.
        for round in 0..4 {
            let mut set = tokio::task::JoinSet::new();
            for i in 0..10 {
                let p = pipe.clone();
                set.spawn(async move {
                    let req = ApiRequestEnvelope {
                        schema_version: API_SCHEMA_VERSION,
                        request_id: format!("fast-{round}-{i}"),
                        method: "window.inspect".into(),
                        params: None,
                    };
                    invoke_pipe(&p, &req, Duration::from_secs(3)).await
                });
            }
            while let Some(res) = set.join_next().await {
                let env = res.expect("join");
                assert!(env.ok, "unexpected IPC error on round {round}: {:?}", env.error);
            }
        }
    }
}
