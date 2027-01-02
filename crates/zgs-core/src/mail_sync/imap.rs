use std::collections::BTreeSet;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use chrono::{Datelike, NaiveDate};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio_native_tls::TlsStream;

use crate::providers::resolve_system_http_proxy_for_host;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CMD_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_LITERAL_BYTES: usize = 512 * 1024;
const MAX_RESPONSE_ITEMS: usize = 4096;
const MAX_FETCH_MESSAGES: usize = 50;
const FETCH_CHUNK_SIZE: usize = 10;
const MAX_PROXY_HEADER_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct RawImapMessage {
    pub uid: u32,
    pub internal_date: Option<String>,
    pub raw_headers: Vec<u8>,
    pub raw_body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct ImapFetchOutcome {
    pub mailbox: String,
    pub uidvalidity: Option<u32>,
    pub highest_uid: u32,
    pub messages: Vec<RawImapMessage>,
}

pub(crate) struct ImapFetchRequest<'a> {
    pub host: &'a str,
    pub port: u16,
    pub proxy_mode: &'a str,
    pub email: &'a str,
    pub password: &'a str,
    pub mailbox: &'a str,
    pub since: NaiveDate,
    pub prev_uidvalidity: Option<u32>,
    pub prev_last_uid: u32,
    pub force_full_window: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProxyEndpoint {
    pub host: String,
    pub port: u16,
    pub auth_header: Option<String>,
    pub use_tls: bool,
}

pub(crate) fn parse_proxy_endpoint(proxy_url: &str) -> Result<ProxyEndpoint, String> {
    let trimmed = proxy_url.trim().trim_end_matches('/');
    let (use_tls, rest) = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        (false, &trimmed[7..])
    } else if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        (true, &trimmed[8..])
    } else if trimmed.contains("://") {
        return Err("Only http:// or https:// proxy URLs are supported for IMAP CONNECT tunneling.".into());
    } else {
        (false, trimmed)
    };
    let rest = rest.split('/').next().unwrap_or(rest);
    let (auth_opt, hostport) = match rest.rsplit_once('@') {
        Some((creds, hp)) => (Some(creds), hp),
        None => (None, rest),
    };
    let default_port = if use_tls { Some(443u16) } else { None };
    let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
        let Some((h, port_part)) = bracketed.split_once(']') else {
            return Err("Invalid IPv6 proxy host.".into());
        };
        let p = match port_part.strip_prefix(':') {
            Some(s) => s
                .parse::<u16>()
                .map_err(|_| "Invalid proxy port number.".to_string())?,
            None if port_part.is_empty() => default_port.unwrap_or(8080),
            None => return Err("Invalid IPv6 proxy host or port.".into()),
        };
        (h.to_string(), p)
    } else if let Some((h, p_str)) = hostport.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| "Invalid proxy port number.".to_string())?;
        (h.to_string(), p)
    } else if let Some(p) = default_port {
        (hostport.to_string(), p)
    } else {
        return Err("Proxy address must include :port (e.g. http://127.0.0.1:7897).".into());
    };
    if host.is_empty()
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
        || port == 0
    {
        return Err("Invalid proxy host or port.".into());
    }
    let auth_header = auth_opt.map(|creds| {
        let encoded = base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
        format!("Basic {encoded}")
    });
    Ok(ProxyEndpoint {
        host,
        port,
        auth_header,
        use_tls,
    })
}

#[cfg(test)]
pub(crate) fn parse_http_proxy_endpoint(
    proxy_url: &str,
) -> Result<(String, u16, Option<String>), String> {
    let ep = parse_proxy_endpoint(proxy_url)?;
    if ep.use_tls {
        return Err("Expected http:// proxy endpoint.".into());
    }
    Ok((ep.host, ep.port, ep.auth_header))
}

enum ProxyStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ProxyStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

fn validate_imap_host(host: &str) -> Result<(), String> {
    if host.is_empty()
        || host.len() > 253
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | ':' | '@'))
    {
        return Err("Invalid IMAP hostname.".into());
    }
    Ok(())
}

async fn connect_via_http_proxy(
    proxy_url: &str,
    target_host: &str,
    target_port: u16,
) -> Result<ProxyStream, String> {
    let ep = parse_proxy_endpoint(proxy_url)?;
    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((ep.host.as_str(), ep.port)),
    )
    .await
    .map_err(|_| format!("Timed out connecting to proxy {}:{}", ep.host, ep.port))?
    .map_err(|e| format!("Failed connecting to proxy {}:{}: {e}", ep.host, ep.port))?;

    let mut stream = if ep.use_tls {
        let native_connector = native_tls::TlsConnector::new()
            .map_err(|e| format!("Proxy TLS initialization failed: {e}"))?;
        let connector = tokio_native_tls::TlsConnector::from(native_connector);
        let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(&ep.host, tcp))
            .await
            .map_err(|_| format!("Proxy TLS handshake timed out for {}:{}", ep.host, ep.port))?
            .map_err(|e| format!("Proxy TLS handshake failed for {}:{}: {e}", ep.host, ep.port))?;
        ProxyStream::Tls(Box::new(tls))
    } else {
        ProxyStream::Plain(tcp)
    };

    let mut req = format!(
        "CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let Some(auth) = ep.auth_header {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");

    tokio::time::timeout(CONNECT_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "Timed out sending proxy CONNECT request.".to_string())?
        .map_err(|e| format!("Failed sending proxy CONNECT request: {e}"))?;
    tokio::time::timeout(CONNECT_TIMEOUT, stream.flush())
        .await
        .map_err(|_| "Timed out flushing proxy CONNECT request.".to_string())?
        .map_err(|e| format!("Failed flushing proxy CONNECT request: {e}"))?;

    let mut resp = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let n = stream
                .read(&mut byte)
                .await
                .map_err(|e| format!("Proxy CONNECT read error: {e}"))?;
            if n == 0 {
                return Err("Proxy closed connection during CONNECT.".to_string());
            }
            resp.push(byte[0]);
            if resp.len() >= 4 && &resp[resp.len() - 4..] == b"\r\n\r\n" {
                break;
            }
            if resp.len() > MAX_PROXY_HEADER_BYTES {
                return Err("Proxy CONNECT response header too large.".to_string());
            }
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|_| "Timed out waiting for proxy CONNECT response.".to_string())??;

    let status_line = String::from_utf8_lossy(&resp)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let ok = status_line.starts_with("HTTP/1.")
        && status_line
            .split_whitespace()
            .nth(1)
            .is_some_and(|code| code == "200");
    if !ok {
        return Err(format!("Proxy CONNECT rejected: {status_line}"));
    }
    Ok(stream)
}

async fn connect_imaps(
    host: &str,
    port: u16,
    proxy_mode: &str,
) -> Result<BufReader<TlsStream<ProxyStream>>, String> {
    validate_imap_host(host)?;
    let chosen_proxy = match proxy_mode.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => resolve_system_http_proxy_for_host(host),
        "direct" => None,
        _ => Some(proxy_mode.trim().to_string()),
    };

    let transport = if let Some(proxy_url) = chosen_proxy {
        connect_via_http_proxy(&proxy_url, host, port).await?
    } else {
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
            .await
            .map_err(|_| format!("Timed out connecting to {host}:{port}"))?
            .map_err(|e| format!("Failed connecting to {host}:{port}: {e}"))?;
        ProxyStream::Plain(tcp)
    };

    let native_connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("TLS initialization failed: {e}"))?;
    let connector = tokio_native_tls::TlsConnector::from(native_connector);
    let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(host, transport))
        .await
        .map_err(|_| format!("TLS handshake timed out for {host}:{port}"))?
        .map_err(|e| format!("TLS handshake failed for {host}:{port}: {e}"))?;

    Ok(BufReader::new(tls))
}

#[derive(Debug)]
pub(crate) struct ImapLiteral {
    pub(crate) prefix: String,
    pub(crate) data: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct ImapResponseItem {
    pub(crate) line: String,
    pub(crate) literals: Vec<ImapLiteral>,
}

struct ImapReadOnlyClient {
    io: BufReader<TlsStream<ProxyStream>>,
    next_tag: u32,
    desynced: bool,
}

impl ImapReadOnlyClient {
    async fn connect(host: &str, port: u16, proxy_mode: &str) -> Result<Self, String> {
        let io = connect_imaps(host, port, proxy_mode).await?;
        let mut client = Self {
            io,
            next_tag: 1,
            desynced: false,
        };
        let greeting = client.read_line_bounded().await?;
        if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
            return Err(format!("Unexpected IMAP greeting: {}", sanitize_imap_err(&greeting)));
        }
        Ok(client)
    }

    fn alloc_tag(&mut self) -> String {
        let t = format!("A{:04}", self.next_tag);
        self.next_tag = self.next_tag.wrapping_add(1);
        t
    }

    async fn read_line_bounded(&mut self) -> Result<String, String> {
        let mut buf = Vec::with_capacity(256);
        let res = tokio::time::timeout(CMD_TIMEOUT, async {
            loop {
                let avail = self
                    .io
                    .fill_buf()
                    .await
                    .map_err(|e| format!("IMAP read error: {e}"))?;
                if avail.is_empty() {
                    if buf.is_empty() {
                        return Err("IMAP server closed connection unexpectedly.".to_string());
                    }
                    break;
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    let take = pos + 1;
                    if buf.len() + take > MAX_LINE_BYTES {
                        return Err("IMAP response line exceeded size limit.".to_string());
                    }
                    buf.extend_from_slice(&avail[..take]);
                    self.io.consume(take);
                    break;
                }
                if buf.len() + avail.len() > MAX_LINE_BYTES {
                    return Err("IMAP response line exceeded size limit.".to_string());
                }
                buf.extend_from_slice(avail);
                let len = avail.len();
                self.io.consume(len);
            }
            Ok::<(), String>(())
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                self.desynced = true;
                return Err(e);
            }
            Err(_) => {
                self.desynced = true;
                return Err("IMAP read timed out.".to_string());
            }
        }

        let s = String::from_utf8_lossy(&buf)
            .trim_end_matches(&['\r', '\n'][..])
            .to_string();
        Ok(s)
    }

    async fn read_exact_bounded(&mut self, len: usize) -> Result<Vec<u8>, String> {
        if len > MAX_LITERAL_BYTES {
            self.desynced = true;
            return Err(format!("IMAP literal too large ({len} bytes)."));
        }
        let mut buf = vec![0u8; len];
        match tokio::time::timeout(CMD_TIMEOUT, self.io.read_exact(&mut buf)).await {
            Ok(Ok(_)) => Ok(buf),
            Ok(Err(e)) => {
                self.desynced = true;
                Err(format!("IMAP literal read error: {e}"))
            }
            Err(_) => {
                self.desynced = true;
                Err("IMAP literal read timed out.".to_string())
            }
        }
    }

    async fn read_item(&mut self) -> Result<ImapResponseItem, String> {
        let mut full_line = self.read_line_bounded().await?;
        let mut current_prefix = full_line.clone();
        let mut literals = Vec::new();
        while let Some(lit_len) = parse_trailing_literal_len(&current_prefix) {
            let data = self.read_exact_bounded(lit_len).await?;
            literals.push(ImapLiteral {
                prefix: current_prefix,
                data,
            });
            let cont = self.read_line_bounded().await?;
            full_line.push(' ');
            full_line.push_str(&cont);
            current_prefix = cont;
            if literals.len() >= 16 {
                break;
            }
        }
        Ok(ImapResponseItem {
            line: full_line,
            literals,
        })
    }

    async fn write_all_timed(&mut self, data: &[u8]) -> Result<(), String> {
        let write_res = tokio::time::timeout(CMD_TIMEOUT, self.io.get_mut().write_all(data)).await;
        match write_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                self.desynced = true;
                return Err(format!("IMAP write error: {e}"));
            }
            Err(_) => {
                self.desynced = true;
                return Err("IMAP write timed out.".to_string());
            }
        }
        match tokio::time::timeout(CMD_TIMEOUT, self.io.get_mut().flush()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.desynced = true;
                Err(format!("IMAP flush error: {e}"))
            }
            Err(_) => {
                self.desynced = true;
                Err("IMAP flush timed out.".to_string())
            }
        }
    }

    async fn read_until_tagged(&mut self, tag: &str) -> Result<(String, Vec<ImapResponseItem>), String> {
        let prefix = format!("{tag} ");
        let mut items = Vec::new();
        for _ in 0..MAX_RESPONSE_ITEMS {
            let item = self.read_item().await?;
            if item.line.starts_with(&prefix) {
                return Ok((item.line, items));
            }
            items.push(item);
        }
        self.desynced = true;
        Err("IMAP response exceeded maximum line count.".into())
    }

    async fn run_cmd(&mut self, cmd: &str) -> Result<(String, Vec<ImapResponseItem>), String> {
        if self.desynced {
            return Err("IMAP connection aborted after prior transport or timeout error.".into());
        }
        let tag = self.alloc_tag();
        let raw = format!("{tag} {cmd}\r\n");
        self.write_all_timed(raw.as_bytes()).await?;
        self.read_until_tagged(&tag).await
    }

    async fn login(&mut self, email: &str, password: &str) -> Result<(), String> {
        let tag = self.alloc_tag();
        let u_bytes = email.as_bytes();
        let p_bytes = password.as_bytes();
        let step1 = format!("{tag} LOGIN {{{}}}\r\n", u_bytes.len());
        self.write_all_timed(step1.as_bytes()).await?;
        let cont1 = self.read_line_bounded().await?;
        if !cont1.starts_with('+') {
            return Err(format!("IMAP login rejected username step: {}", sanitize_imap_err(&cont1)));
        }
        let mut step2 = Vec::with_capacity(u_bytes.len() + 32);
        step2.extend_from_slice(u_bytes);
        step2.extend_from_slice(format!(" {{{}}}\r\n", p_bytes.len()).as_bytes());
        self.write_all_timed(&step2).await?;
        let cont2 = self.read_line_bounded().await?;
        if !cont2.starts_with('+') {
            return Err(format!("IMAP login rejected password step: {}", sanitize_imap_err(&cont2)));
        }
        let mut step3 = Vec::with_capacity(p_bytes.len() + 2);
        step3.extend_from_slice(p_bytes);
        step3.extend_from_slice(b"\r\n");
        self.write_all_timed(&step3).await?;
        let (done, _) = self.read_until_tagged(&tag).await?;
        if !is_tagged_ok(&done, &tag) {
            return Err(format!("IMAP login failed: {}", sanitize_imap_err(&done)));
        }
        Ok(())
    }

    async fn send_client_id_best_effort(&mut self) -> Result<(), String> {
        // RFC 2971 ID is optional: ignore tagged NO/BAD, but propagate transport/timeout failures
        // so a desynced stream is aborted immediately.
        let _ = self
            .run_cmd("ID (\"name\" \"ZGSTokenBar\" \"version\" \"3.0.0\")")
            .await?;
        Ok(())
    }

    async fn examine_mailbox(&mut self, requested: &str) -> Result<(String, Option<u32>), String> {
        let candidates: Vec<&str> = if requested.eq_ignore_ascii_case("auto") || requested.is_empty()
        {
            vec!["[Gmail]/All Mail", "INBOX"]
        } else {
            vec![requested]
        };
        let mut last_err = String::from("Unable to open mailbox.");
        for mb in candidates {
            let quoted = imap_quote(mb);
            let cmd = format!("EXAMINE {quoted}");
            let (done, items) = self.run_cmd(&cmd).await?;
            let tag = done.split_whitespace().next().unwrap_or("");
            if is_tagged_ok(&done, tag) {
                let uidvalidity = items.iter().find_map(|it| parse_uidvalidity(&it.line));
                return Ok((mb.to_string(), uidvalidity));
            }
            last_err = sanitize_imap_err(&done);
        }
        Err(format!("IMAP EXAMINE failed: {last_err}"))
    }

    async fn search_billing_uids(
        &mut self,
        since: NaiveDate,
        min_uid_exclusive: u32,
    ) -> Result<Vec<u32>, String> {
        let since_str = format_imap_since_date(since);
        let scope = if min_uid_exclusive > 0 {
            format!("UID {}:*", min_uid_exclusive.saturating_add(1))
        } else {
            format!("SINCE {since_str}")
        };
        let queries = [
            format!("UID SEARCH {scope} FROM \"googleplay-noreply@google.com\""),
            format!("UID SEARCH {scope} FROM \"payments-noreply@google.com\""),
            format!("UID SEARCH {scope} FROM \"googleone-noreply@google.com\""),
            format!("UID SEARCH {scope} FROM \"noreply-payments@google.com\""),
            format!("UID SEARCH {scope} SUBJECT \"Google One\""),
            format!("UID SEARCH {scope} SUBJECT \"Google AI\""),
        ];
        let mut uids = BTreeSet::new();
        for q in &queries {
            let (done, items) = self.run_cmd(q).await?;
            let tag = done.split_whitespace().next().unwrap_or("");
            if !is_tagged_ok(&done, tag) {
                return Err(format!("IMAP UID SEARCH failed: {}", sanitize_imap_err(&done)));
            }
            for it in &items {
                for uid in parse_search_uids(&it.line) {
                    if uid > min_uid_exclusive {
                        uids.insert(uid);
                    }
                }
            }
        }
        let mut all: Vec<u32> = uids.into_iter().collect();
        if all.len() > MAX_FETCH_MESSAGES {
            all = all.split_off(all.len() - MAX_FETCH_MESSAGES);
        }
        Ok(all)
    }

    async fn fetch_messages(&mut self, uids: &[u32]) -> Result<Vec<RawImapMessage>, String> {
        let mut out = Vec::new();
        for chunk in uids.chunks(FETCH_CHUNK_SIZE) {
            let set = chunk
                .iter()
                .map(|u| u.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let cmd = format!(
                "UID FETCH {set} (UID INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO DELIVERED-TO X-FORWARDED-TO X-FORWARDED-FOR X-ORIGINAL-TO RESENT-TO SUBJECT DATE CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT]<0.131072>)"
            );
            let (done, items) = self.run_cmd(&cmd).await?;
            let tag = done.split_whitespace().next().unwrap_or("");
            if !is_tagged_ok(&done, tag) {
                return Err(format!("IMAP UID FETCH failed: {}", sanitize_imap_err(&done)));
            }
            for it in items {
                if let Some(msg) = parse_fetch_item(it) {
                    out.push(msg);
                }
            }
        }
        Ok(out)
    }

    async fn logout(mut self) {
        if !self.desynced {
            let _ = self.run_cmd("LOGOUT").await;
        }
    }
}

pub(crate) async fn fetch_billing_messages_readonly(
    req: ImapFetchRequest<'_>,
) -> Result<ImapFetchOutcome, String> {
    let mut client = ImapReadOnlyClient::connect(req.host, req.port, req.proxy_mode).await?;
    client.login(req.email, req.password).await?;
    client.send_client_id_best_effort().await?;
    let (opened_mailbox, uidvalidity) = client.examine_mailbox(req.mailbox).await?;

    let use_incremental = !req.force_full_window
        && req.prev_last_uid > 0
        && uidvalidity.is_some()
        && uidvalidity == req.prev_uidvalidity;
    let min_uid_exclusive = if use_incremental { req.prev_last_uid } else { 0 };

    let uids = client.search_billing_uids(req.since, min_uid_exclusive).await?;
    let mut highest_uid = if use_incremental { req.prev_last_uid } else { 0 };
    if let Some(&max_u) = uids.last() {
        highest_uid = highest_uid.max(max_u);
    }
    let messages = if uids.is_empty() {
        Vec::new()
    } else {
        client.fetch_messages(&uids).await?
    };
    for m in &messages {
        highest_uid = highest_uid.max(m.uid);
    }
    client.logout().await;

    Ok(ImapFetchOutcome {
        mailbox: opened_mailbox,
        uidvalidity,
        highest_uid,
        messages,
    })
}

pub(crate) fn parse_trailing_literal_len(line: &str) -> Option<usize> {
    let trimmed = line.trim_end();
    let without_close = trimmed.strip_suffix('}')?;
    let open = without_close.rfind('{')?;
    let digits = &without_close[open + 1..];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

pub(crate) fn parse_uidvalidity(line: &str) -> Option<u32> {
    let upper = line.to_ascii_uppercase();
    let idx = upper.find("UIDVALIDITY ")?;
    let rest = &line[idx + "UIDVALIDITY ".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

pub(crate) fn parse_search_uids(line: &str) -> Vec<u32> {
    let trimmed = line.trim();
    if !trimmed.to_ascii_uppercase().starts_with("* SEARCH") {
        return Vec::new();
    }
    trimmed[8..]
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u32>().ok())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchLiteralSection {
    Headers,
    Body,
}

fn classify_fetch_literal_section(prefix: &str) -> Option<FetchLiteralSection> {
    let trimmed = prefix.trim_end();
    let open_brace = trimmed.rfind('{')?;
    let mut before = trimmed[..open_brace].trim_end();
    // Strip optional IMAP partial origin suffix `<offset>` (e.g. `BODY[TEXT]<0>`).
    if let Some(without_gt) = before.strip_suffix('>')
        && let Some(lt) = without_gt.rfind('<')
        && !without_gt[lt + 1..].is_empty()
        && without_gt[lt + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        before = without_gt[..lt].trim_end();
    }
    let upper = before.to_ascii_uppercase();
    if upper.ends_with("BODY[TEXT]") || upper.ends_with("BODY.PEEK[TEXT]") {
        return Some(FetchLiteralSection::Body);
    }
    if upper.ends_with(']') {
        let body_start = upper
            .rfind("BODY.PEEK[")
            .or_else(|| upper.rfind("BODY["))?;
        let bracket_open = upper[body_start..].find('[')? + body_start;
        let inner = &upper[bracket_open + 1..upper.len() - 1];
        if !inner.contains(']') && inner.starts_with("HEADER") {
            return Some(FetchLiteralSection::Headers);
        }
    }
    None
}

pub(crate) fn parse_fetch_item(item: ImapResponseItem) -> Option<RawImapMessage> {
    let upper = item.line.to_ascii_uppercase();
    if !upper.starts_with("* ") || !upper.contains(" FETCH ") {
        return None;
    }
    let uid = extract_uid_from_fetch(&item.line)?;
    let internal_date = extract_quoted_field(&item.line, "INTERNALDATE ");

    let mut raw_headers = Vec::new();
    let mut raw_body = Vec::new();
    for lit in item.literals {
        match classify_fetch_literal_section(&lit.prefix) {
            Some(FetchLiteralSection::Headers) => raw_headers = lit.data,
            Some(FetchLiteralSection::Body) => raw_body = lit.data,
            None => {}
        }
    }

    Some(RawImapMessage {
        uid,
        internal_date,
        raw_headers,
        raw_body,
    })
}

fn extract_uid_from_fetch(line: &str) -> Option<u32> {
    let upper = line.to_ascii_uppercase();
    let mut search_from = 0usize;
    while let Some(rel) = upper[search_from..].find("UID ") {
        let abs = search_from + rel;
        let prev_ok = abs == 0
            || matches!(
                upper.as_bytes()[abs - 1],
                b' ' | b'(' | b'\t'
            );
        if prev_ok {
            let digits: String = line[abs + 4..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(uid) = digits.parse::<u32>() {
                return Some(uid);
            }
        }
        search_from = abs + 4;
    }
    None
}

fn extract_quoted_field(line: &str, label: &str) -> Option<String> {
    let upper = line.to_ascii_uppercase();
    let idx = upper.find(label)?;
    let rest = line[idx + label.len()..].trim_start();
    let inner = rest.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn is_tagged_ok(line: &str, tag: &str) -> bool {
    let prefix = format!("{tag} OK");
    line.len() >= prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(&prefix)
}

fn imap_quote(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub(crate) fn sanitize_imap_err(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.len() > 160 {
        let mut end = 160;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn format_imap_since_date(d: NaiveDate) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon = MONTHS[(d.month0() as usize).min(11)];
    format!("{:02}-{mon}-{}", d.day(), d.year())
}
