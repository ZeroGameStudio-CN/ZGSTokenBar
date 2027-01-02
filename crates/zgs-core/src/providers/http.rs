use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::Value;

pub(super) fn oauth_refresh_disabled() -> bool {
    std::env::var("ZTB_DISABLE_REFRESH")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub(super) fn agy_local_miss_at() -> &'static Mutex<Option<DateTime<Utc>>> {
    static MISS: OnceLock<Mutex<Option<DateTime<Utc>>>> = OnceLock::new();
    MISS.get_or_init(|| Mutex::new(None))
}

pub(super) fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(trimmed.to_string());
        }
        return None;
    }
    if trimmed.contains(char::is_whitespace) || trimmed.contains(';') {
        return None;
    }
    Some(format!("http://{trimmed}"))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ParsedProxyConfig {
    pub(super) all: Option<String>,
    pub(super) http: Option<String>,
    pub(super) https: Option<String>,
}

pub(super) fn parse_windows_proxy_server(raw: &str) -> ParsedProxyConfig {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedProxyConfig::default();
    }
    if !trimmed.contains('=') {
        return ParsedProxyConfig {
            all: normalize_proxy_url(trimmed),
            ..Default::default()
        };
    }
    let mut cfg = ParsedProxyConfig::default();
    for part in trimmed.split(';') {
        let Some((scheme, addr)) = part.trim().split_once('=') else {
            continue;
        };
        let Some(url) = normalize_proxy_url(addr) else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "http" => cfg.http = Some(url),
            "https" => cfg.https = Some(url),
            _ => {}
        }
    }
    cfg
}

pub(super) fn merge_no_proxy_csv(extra: &[Option<String>]) -> String {
    let mut entries: Vec<String> = vec!["localhost".into(), "127.0.0.1".into(), "::1".into()];
    for raw in extra.iter().flatten() {
        for part in raw.split([',', ';']) {
            let t = part.trim();
            if t.is_empty() {
                continue;
            }
            if !entries.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                entries.push(t.to_string());
            }
        }
    }
    entries.join(",")
}

fn no_proxy_csv_for_reqwest(no_proxy_csv: &str) -> String {
    no_proxy_csv
        .split([',', ';'])
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("<local>"))
        .collect::<Vec<_>>()
        .join(",")
}

fn read_windows_system_proxy() -> (ParsedProxyConfig, Option<String>) {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\0"
        .encode_utf16()
        .collect();
    let enable_name: Vec<u16> = "ProxyEnable\0".encode_utf16().collect();
    let mut enabled: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(enable_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut enabled as *mut u32).cast()),
            Some(&mut len),
        )
        .is_ok()
    };
    if !ok || enabled == 0 {
        return (ParsedProxyConfig::default(), None);
    }

    let read_sz = |name: &str| -> Option<String> {
        let wide_name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut bytes: u32 = 0;
        let query_ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(wide_name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut bytes),
            )
            .is_ok()
        };
        if !query_ok || !(2..=16_384).contains(&bytes) {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let read_ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                PCWSTR(wide_name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .is_ok()
        };
        if !read_ok {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };

    let server = read_sz("ProxyServer")
        .map(|s| parse_windows_proxy_server(&s))
        .unwrap_or_default();
    let override_list = read_sz("ProxyOverride");
    (server, override_list)
}

fn resolve_env_proxy() -> (ParsedProxyConfig, Option<String>) {
    let get = |k1: &str, k2: &str| {
        std::env::var(k1)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var(k2).ok().filter(|s| !s.trim().is_empty()))
    };
    let all = get("ALL_PROXY", "all_proxy").and_then(|v| normalize_proxy_url(&v));
    let http = get("HTTP_PROXY", "http_proxy").and_then(|v| normalize_proxy_url(&v));
    let https = get("HTTPS_PROXY", "https_proxy").and_then(|v| normalize_proxy_url(&v));
    let no_proxy = get("NO_PROXY", "no_proxy");
    (ParsedProxyConfig { all, http, https }, no_proxy)
}

pub(super) const MAX_PROVIDER_JSON_BYTES: usize = 512 * 1024;
pub(crate) const MAX_SMALL_JSON_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_STORE_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn read_file_bytes_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(buf)
}

pub(crate) fn read_file_to_string_bounded(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    let bytes = read_file_bytes_bounded(path, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub(crate) fn host_matches_no_proxy(host: &str, no_proxy_csv: &str) -> bool {
    let target = host.trim().trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    for raw in no_proxy_csv.split([',', ';']) {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "<local>" {
            if !target.contains('.') {
                return true;
            }
            continue;
        }
        if pat == "*" || target == pat {
            return true;
        }
        if let Some(rest) = pat.strip_prefix("*.") {
            if target == rest || target.ends_with(&format!(".{rest}")) {
                return true;
            }
            continue;
        }
        if let Some(rest) = pat.strip_prefix('.') {
            if target == rest || target.ends_with(&pat) {
                return true;
            }
            continue;
        }
        if let Some(prefix) = pat.strip_suffix('*') {
            if target.starts_with(prefix) {
                return true;
            }
            continue;
        }
        if let Some((net, bits)) = pat.split_once('/') {
            if bits == "8" && net.starts_with("127.") && target.starts_with("127.") {
                return true;
            }
            if net == "::1" && target == "::1" {
                return true;
            }
        }
    }
    false
}

/// Resolve the active HTTP/HTTPS proxy URL for a target host using the same env + Windows
/// Registry precedence as `build_http_client_with_timeout`, honoring NO_PROXY/ProxyOverride.
pub(crate) fn resolve_system_http_proxy_for_host(target_host: &str) -> Option<String> {
    let disabled = std::env::var("ZTB_DISABLE_PROXY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if disabled {
        return None;
    }
    let (env_cfg, env_no) = resolve_env_proxy();
    let (cfg, win_no) = if env_cfg.all.is_some() || env_cfg.http.is_some() || env_cfg.https.is_some()
    {
        (env_cfg, None)
    } else {
        read_windows_system_proxy()
    };
    let no_proxy_csv = merge_no_proxy_csv(&[env_no, win_no]);
    if host_matches_no_proxy(target_host, &no_proxy_csv) {
        return None;
    }
    // Prefer an explicit `http://` proxy when available to avoid redundant TLS-in-TLS on IMAP
    // CONNECT tunnels; fall back to `https://` if that is the only configured proxy.
    let candidates = [cfg.https, cfg.all, cfg.http];
    candidates
        .iter()
        .flatten()
        .find(|u| u.len() >= 7 && u[..7].eq_ignore_ascii_case("http://"))
        .cloned()
        .or_else(|| candidates.into_iter().flatten().next())
}

pub(crate) fn build_direct_http_client_with_timeout(timeout: Duration) -> Client {
    Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("ZGSTokenBar/3.0")
        .no_proxy()
        .build()
        .expect("failed to construct bounded HTTP client")
}

pub(crate) fn build_http_client_with_timeout(timeout: Duration) -> Client {
    let mut builder = Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("ZGSTokenBar/3.0")
        .no_proxy();

    let disabled = std::env::var("ZTB_DISABLE_PROXY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !disabled {
        let (env_cfg, env_no) = resolve_env_proxy();
        let (cfg, win_no) = if env_cfg.all.is_some() || env_cfg.http.is_some() || env_cfg.https.is_some() {
            (env_cfg, None)
        } else {
            read_windows_system_proxy()
        };
        let reqwest_no_proxy = no_proxy_csv_for_reqwest(&merge_no_proxy_csv(&[env_no, win_no]));
        let attach_no_proxy = |p: reqwest::Proxy| {
            p.no_proxy(reqwest::NoProxy::from_string(&reqwest_no_proxy))
        };
        if let Some(url) = cfg.http
            && let Ok(p) = reqwest::Proxy::http(&url)
        {
            builder = builder.proxy(attach_no_proxy(p));
        }
        if let Some(url) = cfg.https
            && let Ok(p) = reqwest::Proxy::https(&url)
        {
            builder = builder.proxy(attach_no_proxy(p));
        }
        if let Some(url) = cfg.all
            && let Ok(p) = reqwest::Proxy::all(&url)
        {
            builder = builder.proxy(attach_no_proxy(p));
        }
    }

    builder
        .build()
        .unwrap_or_else(|_| build_direct_http_client_with_timeout(timeout))
}

pub(super) fn build_http_client() -> Client {
    build_http_client_with_timeout(Duration::from_secs(12))
}

pub(crate) async fn read_bytes_bounded(mut resp: reqwest::Response, max_bytes: usize) -> Option<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

pub(super) async fn read_json_bounded(resp: reqwest::Response, max_bytes: usize) -> Option<Value> {
    let bytes = read_bytes_bounded(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn oauth_refresh_lock(key: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub(super) fn sanitize_network_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "network timeout".into()
    } else if err.is_connect() {
        "connection error".into()
    } else if err.is_decode() {
        "decode error".into()
    } else {
        "request error".into()
    }
}

pub(super) fn claude_backoff_map() -> &'static Mutex<HashMap<String, DateTime<Utc>>> {
    static MAP: OnceLock<Mutex<HashMap<String, DateTime<Utc>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn is_auth_error_text(err: &str) -> bool {
    let l = err.to_ascii_lowercase();
    l.contains("401")
        || l.contains("403")
        || l.contains("unauthorized")
        || l.contains("forbidden")
        || l.contains("revoked")
        || l.contains("invalid_grant")
        || l.contains("expired")
        || l.contains("auth_required")
        || l.contains("ineligible")
}

pub(super) struct TempDirGuard(pub(super) PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        for attempt in 0..4 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
}

pub(super) fn scrub_and_remove_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let len = (meta.len() as usize).min(64 * 1024);
        if len > 0 {
            let _ = fs::write(path, vec![0u8; len]);
        }
    }
    let _ = fs::remove_file(path);
}

pub(super) async fn run_command_output_bounded(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    use tokio::io::AsyncReadExt;
    const MAX_CLI_PIPE_BYTES: u64 = 2 * 1024 * 1024;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let read_capped = |pipe: Option<tokio::process::ChildStdout>| async move {
        let mut buf = Vec::new();
        if let Some(s) = pipe {
            let _ = s.take(MAX_CLI_PIPE_BYTES).read_to_end(&mut buf).await;
        }
        buf
    };
    let read_err_capped = |pipe: Option<tokio::process::ChildStderr>| async move {
        let mut buf = Vec::new();
        if let Some(s) = pipe {
            let _ = s.take(MAX_CLI_PIPE_BYTES).read_to_end(&mut buf).await;
        }
        buf
    };
    match tokio::time::timeout(timeout, async {
        let (status, stdout, stderr) =
            tokio::join!(child.wait(), read_capped(stdout_pipe), read_err_capped(stderr_pipe));
        status.ok().map(|s| std::process::Output {
            status: s,
            stdout,
            stderr,
        })
    })
    .await
    {
        Ok(res) => res,
        Err(_) => {
            // Explicitly kill and await termination so Windows releases `current_dir` handles
            // before temporary credential directories are cleaned up.
            let _ = child.kill().await;
            None
        }
    }
}
